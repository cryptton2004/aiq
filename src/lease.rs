//! What runs in a checkout. A command aiq starts there is recorded in a
//! small file of `<AIQ_HOME>/running/` until it has ended. A record whose
//! aiq is gone is a leftover: while anything of it still runs, nothing
//! else may use that checkout, and it is stopped only when it is certain
//! which process it is.

use crate::error::{AiqError, Result};
use crate::events::now_i64;
use crate::owner_only::TOKEN;
use crate::proc::Ended;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// How long a stopped process may take to be gone.
const DYING: Duration = Duration::from_secs(3);
/// After this many minutes a leftover aiq cannot stop is the owner's.
const SAY_AFTER_MIN: u64 = 30;

fn folder() -> Result<PathBuf> {
    Ok(crate::home::dir()?.join("running"))
}

fn file(dir: &Path) -> Result<PathBuf> {
    let name = crate::sha256::hex(dir.to_string_lossy().as_bytes());
    Ok(folder()?.join(format!("{}.json", &name[..24])))
}

/// Written whole or not at all: a crash leaves the old record.
fn write(to: &Path, v: &Value) -> Result<()> {
    if let Some(d) = to.parent() {
        std::fs::create_dir_all(d)?;
    }
    let part = to.with_extension(format!("{}.part", std::process::id()));
    std::fs::write(&part, v.to_string())?;
    std::fs::rename(&part, to)?;
    Ok(())
}

fn read(f: &Path) -> Option<Value> {
    record(f).ok().flatten()
}

/// The record in `f`; an error when there is one that cannot be read now:
/// what runs is not known then. One that is no JSON was torn by a power
/// cut (see [`write`]), which left nothing running either.
fn record(f: &Path) -> Result<Option<Value>> {
    match std::fs::read(f) {
        Ok(b) => Ok(serde_json::from_slice(&b).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            let why = format!("cannot read {}: {e}", f.display());
            Err(AiqError::new("BUSY", why).retryable())
        }
    }
}

/// The record of one running command.
pub struct Lease {
    file: PathBuf,
    record: Value,
}

impl Lease {
    /// Takes `dir` for a command that holds `token` and writes to `log`,
    /// before it is started. An error while something still runs there.
    pub fn take(dir: &Path, token: &str, log: &Path) -> Result<Lease> {
        free(dir)?;
        let me = std::process::id();
        let l = Lease {
            file: file(dir)?,
            record: json!({"dir": dir, "token": token, "log": log, "at": now_i64(),
                "aiq": {"pid": me, "born": born(me)}}),
        };
        write(&l.file, &l.record)?;
        Ok(l)
    }

    /// Which process it is. `pid` must be a child not yet waited for, so
    /// the number cannot be another process's.
    pub fn child(&mut self, pid: u32) -> Result<()> {
        self.record["child"] = json!({"pid": pid, "born": born(pid)});
        write(&self.file, &self.record)
    }

    /// The command has ended.
    pub fn done(self) {
        // A later command's record is not this one's to remove.
        if read(&self.file).is_some_and(|v| v["token"] == self.record["token"]) {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// The token `c` was given, else a new one: never its starter's, so its
/// processes can be told from it.
pub fn token_of(c: &Command) -> String {
    c.get_envs()
        .find(|(k, _)| *k == TOKEN)
        .and_then(|(_, v)| v.map(|v| v.to_string_lossy().to_string()))
        .filter(|v| v != "aiq")
        .unwrap_or_else(crate::jobs::token)
}

/// [`crate::proc::run_watched`] of `c` in its checkout `dir`, under a lease.
pub fn run(
    mut c: Command,
    dir: &Path,
    log: &Path,
    timeout: Duration,
    idle: Option<Duration>,
    on_spawn: &mut dyn FnMut(u32) -> Result<()>,
    on_look: &mut dyn FnMut(),
) -> Result<Ended> {
    let token = token_of(&c);
    c.env(TOKEN, &token);
    let mut l = Lease::take(dir, &token, log)?;
    let r = crate::proc::run_watched(
        c,
        log,
        timeout,
        idle,
        &mut |pid| {
            l.child(pid)?;
            on_spawn(pid)
        },
        on_look,
    );
    if r.is_ok() {
        l.done();
    }
    r
}

/// An error while something of an earlier command still runs in `dir`.
pub fn free(dir: &Path) -> Result<()> {
    match busy(dir)? {
        None => Ok(()),
        Some(why) => Err(AiqError::new("BUSY", why).retryable()),
    }
}

/// What still runs in `dir`, in words, after trying to stop a leftover;
/// `None` when the checkout is free.
pub fn busy(dir: &Path) -> Result<Option<String>> {
    Ok(clear(dir)?.1)
}

/// [`busy`], and whether a leftover was running and has been stopped.
pub fn clear(dir: &Path) -> Result<(bool, Option<String>)> {
    let f = file(dir)?;
    let Some(mut v) = record(&f)? else {
        return Ok((false, None));
    };
    let aiq = &v["aiq"];
    if aiq["pid"] != json!(std::process::id()) && alive(aiq) {
        let who = &aiq["pid"];
        let why = format!("aiq process {who} still works in {}", dir.display());
        return Ok((false, Some(why)));
    }
    let left = runs(&v);
    if left {
        stop(&v);
        let since = Instant::now();
        while runs(&v) && since.elapsed() < DYING {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !runs(&v) {
        let _ = std::fs::remove_file(&f);
        return Ok((left, None));
    }
    if v["stuck_since"].is_null() {
        v["stuck_since"] = json!(now_i64());
        write(&f, &v)?;
    }
    Ok((false, Some(said(&v))))
}

fn said(v: &Value) -> String {
    let who = v["child"]["pid"]
        .as_u64()
        .map_or(String::new(), |p| format!(" (process {p})"));
    format!(
        "what an aiq that is gone started{who} still runs in {}; nothing else starts there until it ends",
        v["dir"].as_str().unwrap_or("")
    )
}

/// Why `dir` waits for a leftover, as last seen; asks and stops nothing.
pub fn waiting(dir: &Path) -> Option<String> {
    read(&file(dir).ok()?)
        .filter(|v| v["stuck_since"].is_i64())
        .map(|v| said(&v))
}

/// The leftovers under `folder` that outlasted aiq's tries for so long
/// that the owner should end them: `(since, why)`.
pub fn stuck(under: &Path) -> Vec<(i64, String)> {
    let long = i64::try_from(SAY_AFTER_MIN * crate::worker::minute_ms()).unwrap_or(i64::MAX);
    let Some(list) = folder().ok().and_then(|d| std::fs::read_dir(d).ok()) else {
        return Vec::new();
    };
    list.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| read(&e.path()))
        .filter(|v| Path::new(v["dir"].as_str().unwrap_or("")).starts_with(under))
        .filter_map(|v| Some((v["stuck_since"].as_i64()?, said(&v))))
        .filter(|(at, _)| now_i64() - at > long)
        .collect()
}

/// Whether the process a record names is still that process.
fn alive(p: &Value) -> bool {
    let pid = p["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
    pid.is_some_and(|n| p["born"].is_u64() && born(n) == p["born"].as_u64())
}

/// Whether anything of the recorded command runs. Unsure counts as yes: a
/// wrong yes only delays.
fn runs(v: &Value) -> bool {
    alive(&v["child"])
        || !holders(v["token"].as_str().unwrap_or("")).is_empty()
        || held_open(Path::new(v["log"].as_str().unwrap_or("")))
}

/// The processes whose environment holds `token` (Linux), but this one.
#[cfg(not(windows))]
fn holders(token: &str) -> Vec<u32> {
    if token.is_empty() {
        return Vec::new();
    }
    let me = std::process::id();
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|p| *p != me && crate::jobs::is_ours(*p, token, ""))
        .collect()
}

/// Windows shows no other process's environment: see [`held_open`].
#[cfg(windows)]
fn holders(_: &str) -> Vec<u32> {
    Vec::new()
}

/// Whether a process still holds the log its command writes to: it and
/// what it started inherit it, and Windows opens a file for one user alone
/// only when nobody else has it open.
#[cfg(windows)]
fn held_open(log: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(log)
    {
        Ok(_) => false,
        // Made just before the start, so without it nothing was started.
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

#[cfg(not(windows))]
fn held_open(_: &Path) -> bool {
    false
}

#[cfg(not(windows))]
fn stop(v: &Value) {
    for p in holders(v["token"].as_str().unwrap_or("")) {
        let _ = Command::new("kill")
            .args(["-KILL", &p.to_string()])
            .stderr(std::process::Stdio::null())
            .status();
    }
}

#[cfg(windows)]
fn stop(v: &Value) {
    let c = &v["child"];
    let pid = c["pid"].as_u64().and_then(|n| u32::try_from(n).ok());
    if let (Some(pid), Some(born)) = (pid, c["born"].as_u64()) {
        crate::win::stop_tree(pid, born);
    }
}

/// When process `pid` was created, in the OS's own unit: with the pid it
/// names one process. `None`: no such process, or it cannot be read.
#[cfg(windows)]
fn born(pid: u32) -> Option<u64> {
    crate::win::born(pid)
}

#[cfg(not(windows))]
fn born(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = stat.rsplit_once(')')?.1.split_whitespace();
    // A process that ended and was not waited for runs no more.
    if f.next()? == "Z" {
        return None;
    }
    f.nth(18)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// A program that runs for a while, on either system.
    fn sleeper(log: &Path) -> Command {
        let mut c = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        let f = std::fs::File::create(log).unwrap();
        c.stdin(Stdio::null())
            .stdout(Stdio::from(f.try_clone().unwrap()))
            .stderr(Stdio::from(f));
        c
    }

    fn log(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp");
        std::fs::create_dir_all(&d).unwrap();
        d.join(format!("lease-{name}-{}.log", std::process::id()))
    }

    /// The proof everything here rests on: with no pid recorded, a live
    /// command is still seen, and an ended one is not.
    #[test]
    fn a_running_command_is_seen_without_its_pid() {
        let l = log("seen");
        let mut c = sleeper(&l);
        let token = crate::jobs::token();
        let mut child = c.env(TOKEN, &token).spawn().unwrap();
        drop(c);
        let v = json!({"token": token, "log": l});
        // Linux shows a new program's environment a moment after its start.
        let start = std::time::Instant::now();
        while !runs(&v) && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(runs(&v));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!runs(&v));
        assert!(!runs(&json!({"token": token, "log": log("never-made")})));
    }

    /// A record that is there but cannot be read holds the checkout; a torn
    /// one and none at all do not.
    #[test]
    fn an_unreadable_record_is_not_a_free_checkout() {
        let l = log("record");
        std::fs::write(&l, "{\"dir\":").unwrap();
        assert!(record(&l).unwrap().is_none());
        assert!(record(&l.with_extension("none")).unwrap().is_none());
        // No file system reads a folder as a file.
        let e = record(l.parent().unwrap()).unwrap_err();
        assert!(e.code == "BUSY" && e.retryable, "{}", e.message);
    }

    /// A pid another process has now is never stopped.
    #[test]
    fn only_the_very_same_process_is_stopped() {
        let l = log("same");
        let token = crate::jobs::token();
        let mut c = sleeper(&l);
        let mut child = c.env(TOKEN, &token).spawn().unwrap();
        drop(c);
        let at = born(child.id()).unwrap();
        let other =
            json!({"token": "another", "log": l, "child": {"pid": child.id(), "born": at - 1}});
        assert!(!alive(&other["child"]));
        stop(&other);
        std::thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none());
        stop(&json!({"token": token, "log": l, "child": {"pid": child.id(), "born": at}}));
        let since = Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(since.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(born(child.id()), None);
    }
}
