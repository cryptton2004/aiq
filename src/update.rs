//! `aiq update`: replaces the running aiq with the latest GitHub release
//! (its zip checked against the `.sha256` published beside it) or with an
//! `aiq.exe` or release zip the owner has, and `aiq update --rollback`
//! puts the one before back. The dashboard's Update panel does the same.
//!
//! A candidate is run (`version --json`) before anything is replaced: it
//! must be aiq, speak the same API, and know aiq.db's schema. The swap is a
//! rename (Windows lets a running exe be renamed, not overwritten): the
//! current exe becomes `aiq.previous.exe`, the candidate takes its place.
//! Workers already running keep the image they started with. `aiq run`
//! restarts itself on the new exe once its current tick ends (it watches
//! `<AIQ_HOME>/restart`); the dashboard restarts itself on the same port.
//! Nothing is swapped while a gate runs in any project (BUSY, retryable).

use crate::error::{AiqError, Result};
use crate::output::Output;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RELEASES: &str = "https://api.github.com/repos/cryptton2004/aiq/releases/latest";
const EXE: &str = std::env::consts::EXE_SUFFIX;

/// The file `aiq run` watches: when it appears, run restarts after its tick.
pub fn restart_file() -> Result<PathBuf> {
    Ok(crate::home::dir()?.join("restart"))
}

static START: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Notes where this exe is, before an update can rename it (main calls it
/// first). An update puts the new exe at this path.
pub fn remember_exe() {
    if let Ok(p) = std::env::current_exe() {
        let _ = START.set(std::fs::canonicalize(&p).unwrap_or(p));
    }
}

/// The path aiq runs from: the new exe after an update.
pub fn current() -> Result<PathBuf> {
    match START.get() {
        Some(p) => Ok(p.clone()),
        None => {
            let p = std::env::current_exe()?;
            Ok(std::fs::canonicalize(&p).unwrap_or(p))
        }
    }
}

fn previous(cur: &Path) -> PathBuf {
    cur.with_file_name(format!("aiq.previous{EXE}"))
}

/// `version --json` of an aiq binary, or why it is not one.
pub fn probe(exe: &Path) -> std::result::Result<Value, String> {
    let out = Command::new(exe)
        .args(["version", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{} is not aiq (it does not run: {e})", exe.display()))?;
    let v: Value = serde_json::from_slice(&out.stdout)
        .map_err(|_| format!("{} is not aiq (no version answer)", exe.display()))?;
    if !v["version"].is_string() || !out.status.success() {
        return Err(format!("{} is not aiq (no version answer)", exe.display()));
    }
    Ok(v)
}

/// What runs now, and what a rollback would bring back.
pub fn status() -> Result<Value> {
    let cur = current()?;
    let prev = previous(&cur);
    let before = prev.exists().then(|| probe(&prev).ok()).flatten();
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"), "api": crate::features::API, "schema": crate::db::schema(),
        "exe": cur.to_string_lossy(), "pid": std::process::id(),
        "previous": before.map(|v| v["version"].clone()),
    }))
}

fn numbers(v: &str) -> Vec<u64> {
    v.trim_start_matches('v')
        .split(['.', '-'])
        .map_while(|p| p.parse().ok())
        .collect()
}

pub(crate) fn curl(url: &str, to: &Path) -> Result<()> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "300",
            "-H",
            "User-Agent: aiq-update",
            "-o",
        ])
        .arg(to)
        .arg(url)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| AiqError::new("UNAVAILABLE", format!("cannot run curl: {e}")))?;
    if !out.status.success() {
        return Err(AiqError::new(
            "UNAVAILABLE",
            format!(
                "could not download {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        )
        .retryable());
    }
    Ok(())
}

pub(crate) fn work_dir(name: &str) -> Result<PathBuf> {
    let d = crate::home::dir()?
        .join("updates")
        .join(format!("{name}-{}", crate::events::now_i64()));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// The latest release: `{"tag", "newer", "zip", "sha256"}` (asset URLs).
pub fn latest() -> Result<Value> {
    let url = std::env::var("AIQ_RELEASES_URL").unwrap_or_else(|_| RELEASES.to_string());
    let d = work_dir("latest")?;
    let f = d.join("latest.json");
    curl(&url, &f)?;
    let r: Value = serde_json::from_slice(&std::fs::read(&f)?)
        .map_err(|_| AiqError::new("UNAVAILABLE", format!("{url} did not answer JSON")))?;
    let _ = std::fs::remove_dir_all(&d);
    let tag = r["tag_name"].as_str().unwrap_or("").to_string();
    let assets: Vec<(String, String)> = r["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some((
                a["name"].as_str()?.to_string(),
                a["browser_download_url"].as_str()?.to_string(),
            ))
        })
        .collect();
    let zip = assets
        .iter()
        .filter(|(n, _)| n.ends_with(".zip"))
        .max_by_key(|(n, _)| n.contains("windows-x64") == cfg!(windows));
    let sum = zip.and_then(|(z, _)| {
        assets
            .iter()
            .find(|(n, _)| *n == format!("{z}.sha256"))
            .map(|(_, u)| u.clone())
    });
    Ok(
        json!({"tag": tag, "newer": numbers(&tag) > numbers(env!("CARGO_PKG_VERSION")),
        "zip": zip.map(|(_, u)| u.clone()), "sha256": sum}),
    )
}

/// The aiq binary inside an extracted release.
fn find_exe(dir: &Path, depth: usize) -> Option<PathBuf> {
    let want = format!("aiq{EXE}");
    let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    if let Some(e) = entries.iter().find(|e| e.file_name() == want.as_str()) {
        return Some(e.path());
    }
    if depth == 0 {
        return None;
    }
    entries
        .iter()
        .filter(|e| e.path().is_dir())
        .find_map(|e| find_exe(&e.path(), depth - 1))
}

fn unzip(zip: &Path, into: &Path) -> Result<PathBuf> {
    unpack(zip, into)?;
    find_exe(into, 2).ok_or_else(|| AiqError::usage(format!("{} holds no aiq{EXE}", zip.display())))
}

/// Unpacks a zip into `into`.
pub(crate) fn unpack(zip: &Path, into: &Path) -> Result<()> {
    // bsdtar's -C cannot enter a folder that is not there yet.
    std::fs::create_dir_all(into)?;
    // Windows 10 and later ship bsdtar, which reads zip files.
    let out = if cfg!(windows) {
        Command::new("tar")
            .arg("-xf")
            .arg(zip)
            .arg("-C")
            .arg(into)
            .output()
    } else {
        Command::new("unzip")
            .arg("-oq")
            .arg(zip)
            .arg("-d")
            .arg(into)
            .output()
    }
    .map_err(|e| {
        AiqError::new(
            "UNAVAILABLE",
            format!("cannot unpack {}: {e}", zip.display()),
        )
    })?;
    if !out.status.success() {
        return Err(AiqError::usage(format!(
            "{} is not a release zip: {}",
            zip.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Downloads the latest release, checks its sha256, and unpacks it.
fn download(rel: &Value) -> Result<PathBuf> {
    let (Some(zip), Some(sum)) = (rel["zip"].as_str(), rel["sha256"].as_str()) else {
        return Err(AiqError::new(
            "NOT_FOUND",
            "the latest release has no zip with a .sha256 beside it",
        ));
    };
    let d = work_dir("release")?;
    let z = fetch_checked(zip, sum, &d)?;
    unzip(&z, &d.join("x"))
}

/// Downloads `zip` into `d` and checks it against the sha256 file at
/// `sum`; the zip's path, or `REFUSED` when they differ.
pub(crate) fn fetch_checked(zip: &str, sum: &str, d: &Path) -> Result<PathBuf> {
    let z = d.join("release.zip");
    let s = d.join("release.zip.sha256");
    curl(zip, &z)?;
    curl(sum, &s)?;
    let want = std::fs::read_to_string(&s)?
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    let have = crate::sha256::hex(&std::fs::read(&z)?);
    if want != have {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "the download does not match its sha256 ({have}, expected {want}); nothing was changed"
            ),
        ));
    }
    Ok(z)
}

/// A file the owner has: an aiq binary or a release zip.
fn local(file: &Path) -> Result<PathBuf> {
    let head = std::fs::read(file)
        .map_err(|e| AiqError::usage(format!("cannot read {}: {e}", file.display())))?;
    if head.starts_with(b"PK") {
        let d = work_dir("zip")?;
        return unzip(file, &d);
    }
    let d = work_dir("file")?;
    let to = d.join(format!("aiq{EXE}"));
    std::fs::write(&to, &head)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(to)
}

/// Bytes uploaded from the dashboard: saved, then as [`local`].
pub fn from_bytes(bytes: &[u8]) -> Result<Value> {
    if bytes.is_empty() {
        return Err(AiqError::usage("the upload is empty"));
    }
    let d = work_dir("upload")?;
    let name = if bytes.starts_with(b"PK") {
        "upload.zip".to_string()
    } else {
        format!("upload{EXE}")
    };
    let f = d.join(name);
    std::fs::write(&f, bytes)?;
    install(&local(&f)?)
}

/// The gates running now, in any project: `<issue> in <project>`. A job
/// row counts while its process may be alive (or, before its pid is
/// written, for its first five minutes). Erring towards "running" only
/// delays an update.
fn running_gates() -> Result<Vec<String>> {
    use crate::db::Db;
    let c = crate::db::open()?;
    let mut st = c
        .prepare(
            "SELECT project, issue, pid, token, program, started FROM jobs
             WHERE kind = 'gate' AND state = 'running' ORDER BY id",
        )
        .db()?;
    type Row = (
        String,
        Option<String>,
        Option<u32>,
        String,
        Option<String>,
        i64,
    );
    let rows: Vec<Row> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .db()?
        .collect::<rusqlite::Result<_>>()
        .db()?;
    let now = crate::events::now_i64();
    Ok(rows
        .into_iter()
        .filter(|(_, _, pid, tok, prog, started)| match pid {
            Some(p) => crate::alive::may_be_ours(*p, tok, prog.as_deref().unwrap_or("")),
            None => now - started < 300_000,
        })
        .map(|(project, issue, ..)| format!("{} in {project}", issue.unwrap_or_default()))
        .collect())
}

/// No swap while a gate runs: the gate's tools stay as they were for the
/// whole run, so a gate is never red because an update ran under it.
fn no_gate_running() -> Result<()> {
    let gates = running_gates()?;
    if gates.is_empty() {
        return Ok(());
    }
    Err(AiqError::new(
        "BUSY",
        format!(
            "a gate is running ({}): aiq is not replaced until it ends; nothing was changed",
            gates.join(", ")
        ),
    )
    .retryable()
    .next("update again once the gate ends (aiq status shows it)"))
}

/// Checks the candidate, swaps it in, and asks `aiq run` to restart.
fn install(cand: &Path) -> Result<Value> {
    no_gate_running()?;
    let v = probe(cand).map_err(AiqError::usage)?;
    if v["api"].as_u64() != Some(u64::from(crate::features::API)) {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "aiq {} speaks API {}, this one {}: not installed",
                v["version"],
                v["api"],
                crate::features::API
            ),
        ));
    }
    let schema = v["schema"].as_u64().unwrap_or(0);
    if schema < crate::db::schema() as u64 {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "aiq {} knows aiq.db schema {schema}, but it is at {} already: not installed",
                v["version"],
                crate::db::schema()
            ),
        ));
    }
    // Again, right before the swap: a gate may have started meanwhile.
    no_gate_running()?;
    let cur = current()?;
    let prev = previous(&cur);
    let stamp = crate::events::now_i64();
    // An old previous may still be running (a worker): move it aside.
    if prev.exists() {
        let aside = cur.with_file_name(format!("aiq.old-{stamp}{EXE}"));
        std::fs::rename(&prev, &aside)?;
        let _ = std::fs::remove_file(&aside);
    }
    // The new exe is copied beside the old one first, so the swap itself
    // is two renames; while it runs, no other copy may take the PC's record.
    let staged = cur.with_file_name(format!("aiq.new-{stamp}{EXE}"));
    std::fs::copy(cand, &staged)?;
    let _swap = crate::installed::Swap::begin();
    std::fs::rename(&cur, &prev)?;
    if let Err(e) = std::fs::rename(&staged, &cur) {
        let _ = std::fs::rename(&prev, &cur);
        let _ = std::fs::remove_file(&staged);
        return Err(e.into());
    }
    sweep(&cur);
    std::fs::write(restart_file()?, format!("updated to {}\n", v["version"]))?;
    Ok(
        json!({"from": env!("CARGO_PKG_VERSION"), "to": v["version"], "exe": cur.to_string_lossy(),
        "previous": prev.to_string_lossy()}),
    )
}

/// Removes old exes moved aside by earlier updates, once nothing runs them.
fn sweep(cur: &Path) {
    let Some(dir) = cur.parent() else { return };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("aiq.old-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Puts the previous aiq back (it becomes current; current becomes previous).
pub fn rollback() -> Result<Value> {
    let cur = current()?;
    let prev = previous(&cur);
    if !prev.exists() {
        return Err(AiqError::new(
            "NOT_FOUND",
            "no previous aiq to roll back to",
        ));
    }
    let v = probe(&prev).map_err(AiqError::usage)?;
    no_gate_running()?;
    if v["schema"].as_u64().unwrap_or(0) < crate::db::schema() as u64 {
        return Err(AiqError::new(
            "REFUSED",
            format!(
                "aiq {} does not know aiq.db's schema ({}): rolling back would stop aiq",
                v["version"],
                crate::db::schema()
            ),
        ));
    }
    let tmp = cur.with_file_name(format!("aiq.old-{}{EXE}", crate::events::now_i64()));
    let _swap = crate::installed::Swap::begin();
    std::fs::rename(&cur, &tmp)?;
    if let Err(e) = std::fs::rename(&prev, &cur) {
        let _ = std::fs::rename(&tmp, &cur);
        return Err(e.into());
    }
    std::fs::rename(&tmp, &prev)?;
    std::fs::write(
        restart_file()?,
        format!("rolled back to {}\n", v["version"]),
    )?;
    Ok(
        json!({"from": env!("CARGO_PKG_VERSION"), "to": v["version"], "exe": cur.to_string_lossy(),
        "previous": prev.to_string_lossy()}),
    )
}

/// The dashboard's `{"from": "release"}`, `{"rollback": true}`.
pub fn act(body: &Value) -> Result<Value> {
    if body["rollback"] == true {
        return rollback();
    }
    let rel = latest()?;
    if rel["newer"] != true && body["force"] != true {
        return Ok(json!({"to": rel["tag"], "up_to_date": true}));
    }
    install(&download(&rel)?)
}

/// `aiq update [--from <file>] [--check] [--rollback]`.
pub fn cmd_update(from: Option<&str>, check: bool, rollback_it: bool) -> Result<Output> {
    let v = if rollback_it {
        rollback()?
    } else if let Some(f) = from {
        install(&local(Path::new(f))?)?
    } else {
        let rel = latest()?;
        if check || rel["newer"] != true {
            let mut s = status()?;
            s["latest"] = rel["tag"].clone();
            s["newer"] = rel["newer"].clone();
            let text = if rel["newer"] == true {
                format!(
                    "aiq {} is out (this is {}): aiq update installs it",
                    rel["tag"].as_str().unwrap_or(""),
                    env!("CARGO_PKG_VERSION")
                )
            } else {
                format!("aiq {} is the latest", env!("CARGO_PKG_VERSION"))
            };
            return Ok(Output::new(s, text));
        }
        install(&download(&rel)?)?
    };
    let text = format!(
        "aiq {} is installed ({} kept as {}); aiq run restarts on it after its current tick; restart aiq serve",
        v["to"].as_str().unwrap_or(""),
        v["from"].as_str().unwrap_or(""),
        v["previous"].as_str().unwrap_or("")
    );
    Ok(Output::new(v, text))
}
