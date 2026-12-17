//! Running the configured commands (ait, the gate, the evidence check).
//!
//! A command in the config is one line: a program and its arguments,
//! separated by spaces, with double quotes around an argument that holds
//! spaces. No shell runs it. A relative program path that names a folder
//! (`tools/x.exe`) is taken from the folder the command runs in.

use crate::error::{AiqError, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Splits a config command line into its words.
pub fn split(line: &str) -> Result<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if quoted {
        return Err(AiqError::config(format!(
            "unbalanced quote in command: {line}"
        )));
    }
    if any {
        words.push(cur);
    }
    if words.is_empty() {
        return Err(AiqError::config("empty command"));
    }
    Ok(words)
}

/// Whether engine words name the `--tools` option.
pub fn names_tools(line: &str) -> bool {
    raw_words(line).iter().any(|w| is_tools(w))
}

fn is_tools(w: &str) -> bool {
    w == "--tools" || w.starts_with("--tools=")
}

/// `line` without its `--tools` option and the tool names after it.
pub fn without_tools(line: &str) -> String {
    let mut out = Vec::new();
    let mut skipping = false;
    for w in raw_words(line) {
        if is_tools(&w) {
            skipping = w == "--tools";
            continue;
        }
        if skipping && !w.starts_with('-') {
            continue;
        }
        skipping = false;
        out.push(w);
    }
    out.join(" ")
}

/// The words of a command line as written (quotes kept), so a line can be
/// put back together after a word is taken out.
fn raw_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in line.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// A command ready to run in `dir`. What it may change is read anew:
/// it forgets the memo's answers (crate::memo).
pub fn command(words: &[String], dir: &Path) -> Result<Command> {
    crate::memo::forget();
    program(words, dir)
}

/// [`command`] for ait, whose reads the memo keeps.
pub fn program(words: &[String], dir: &Path) -> Result<Command> {
    let (prog, args) = words
        .split_first()
        .ok_or_else(|| AiqError::config("empty command"))?;
    let p = PathBuf::from(prog);
    let prog = if p.is_relative() && (prog.contains('/') || prog.contains('\\')) {
        dir.join(p)
    } else {
        p
    };
    let mut c = Command::new(prog);
    c.args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(Stdio::null());
    Ok(c)
}

/// How a long-running command ended.
pub struct Ended {
    /// The exit code, or `None` when it was stopped at the timeout.
    pub code: Option<i32>,
    pub seconds: u64,
    /// Stopped because the process and its children used no CPU for the
    /// idle time `run_watched` was given.
    pub hung: bool,
}

/// Runs `c` with stdout and stderr written to `log`, stopping it (and the
/// processes it started, on Windows) after `timeout`.
pub fn run_logged(
    c: Command,
    log: &Path,
    timeout: Duration,
    on_spawn: &mut dyn FnMut(u32) -> Result<()>,
) -> Result<Ended> {
    run_watched(c, log, timeout, None, on_spawn)
}

/// As [`run_logged`], and with `idle` also stopped once the process and
/// every process it started used no CPU for that long (`hung`). Where the
/// CPU time cannot be read, nothing is ever called hung.
pub fn run_watched(
    mut c: Command,
    log: &Path,
    timeout: Duration,
    idle: Option<Duration>,
    on_spawn: &mut dyn FnMut(u32) -> Result<()>,
) -> Result<Ended> {
    let f = File::create(log)?;
    let g = f.try_clone()?;
    c.stdout(Stdio::from(f)).stderr(Stdio::from(g));
    let start = Instant::now();
    let prog = c.get_program().to_string_lossy().to_string();
    let child = c
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start {prog}: {e}")))?;
    on_spawn(child.id())?;
    let (code, hung) = wait_idle(child, timeout, idle, log)?;
    Ok(Ended {
        code,
        seconds: start.elapsed().as_secs(),
        hung,
    })
}

/// Runs `c` with its stdout written to `out` (stderr dropped), stopped
/// after `timeout`: the exit code, `None` at the timeout, or an error when
/// it could not start.
pub fn run_stdout(mut c: Command, out: &Path, timeout: Duration) -> Result<Option<i32>> {
    c.stdout(Stdio::from(File::create(out)?))
        .stderr(Stdio::null());
    let prog = c.get_program().to_string_lossy().to_string();
    let child = c
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start {prog}: {e}")))?;
    wait(child, timeout)
}

/// Runs `c` with its stdout and stderr written to two fresh files in
/// `scratch`, and reads them back: `None` when it was stopped at `timeout`
/// (`None` waits as long as it takes). Files, not pipes: a process the
/// command started and left running keeps a pipe open, and reading it
/// would wait for that process too.
pub fn output_within(
    mut c: Command,
    timeout: Option<Duration>,
    scratch: &Path,
) -> Result<Option<std::process::Output>> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    std::fs::create_dir_all(scratch)?;
    let stem = format!(
        "out-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    );
    let (out, err) = (
        scratch.join(format!("{stem}.stdout")),
        scratch.join(format!("{stem}.stderr")),
    );
    c.stdin(Stdio::null())
        .stdout(Stdio::from(File::create(&out)?))
        .stderr(Stdio::from(File::create(&err)?));
    let prog = c.get_program().to_string_lossy().to_string();
    let spawned = c
        .spawn()
        .map_err(|e| AiqError::config(format!("could not start {prog}: {e}")));
    let read = |p: &Path| {
        let b = std::fs::read(p).unwrap_or_default();
        let _ = std::fs::remove_file(p);
        b
    };
    let child = match spawned {
        Ok(ch) => ch,
        Err(e) => {
            read(&out);
            read(&err);
            return Err(e);
        }
    };
    let mut child = child;
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if timeout.is_some_and(|t| start.elapsed() > t) {
            kill_tree(&mut child);
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (stdout, stderr) = (read(&out), read(&err));
    Ok(status.map(|status| std::process::Output {
        status,
        stdout,
        stderr,
    }))
}

fn wait(child: Child, timeout: Duration) -> Result<Option<i32>> {
    Ok(wait_idle(child, timeout, None, Path::new(""))?.0)
}

/// Waits for `child`: its exit code (`None` when stopped), and whether it
/// was stopped for using no CPU for `idle`. The CPU time of its process
/// tree is read about four times per `idle` (at most every 30 seconds).
fn wait_idle(
    mut child: Child,
    timeout: Duration,
    idle: Option<Duration>,
    log: &Path,
) -> Result<(Option<i32>, bool)> {
    let start = Instant::now();
    // Each look starts a process list; every 2 minutes is enough to find a
    // gate that has been still for `idle` (minutes).
    let every = idle.map(|d| (d / 4).clamp(Duration::from_millis(200), Duration::from_secs(120)));
    let mut next = start;
    let mut last: Option<u64> = None;
    let mut still = start;
    loop {
        if let Some(st) = child.try_wait()? {
            return Ok((Some(st.code().unwrap_or(-1)), false));
        }
        if start.elapsed() > timeout {
            kill_tree(&mut child);
            return Ok((None, false));
        }
        if let (Some(d), Some(e)) = (idle, every)
            && Instant::now() >= next
        {
            next = Instant::now() + e;
            match tree_cpu(child.id(), log) {
                Some(t) if last == Some(t) => {
                    if still.elapsed() >= d {
                        kill_tree(&mut child);
                        return Ok((None, true));
                    }
                }
                Some(t) => {
                    last = Some(t);
                    still = Instant::now();
                }
                None => still = Instant::now(),
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The CPU time used so far by `root` and the processes below it, in the
/// OS's own units, or `None` when it cannot be read.
fn tree_cpu(root: u32, log: &Path) -> Option<u64> {
    let rows = if cfg!(windows) {
        let out = log.with_extension("cpu.txt");
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId) $($_.KernelModeTime + $_.UserModeTime)\" }",
        ])
        .stdin(Stdio::null());
        if run_stdout(c, &out, Duration::from_secs(20)).ok()? != Some(0) {
            return None;
        }
        std::fs::read_to_string(&out)
            .ok()?
            .lines()
            .filter_map(|l| {
                let mut w = l.split_whitespace().map(|n| n.parse::<u64>().ok());
                Some((w.next()?? as u32, w.next()?? as u32, w.next()??))
            })
            .collect::<Vec<_>>()
    } else {
        std::fs::read_dir("/proc")
            .ok()?
            .filter_map(|e| {
                let pid = e.ok()?.file_name().to_str()?.parse::<u32>().ok()?;
                let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
                // After the command's `)`: state, ppid, ..., utime, stime.
                let f: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
                let ppid = f.get(1)?.parse().ok()?;
                let t = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
                Some((pid, ppid, t))
            })
            .collect::<Vec<_>>()
    };
    tree_sum(&rows, root)
}

/// The sum of the times of `root` and its descendants in `(pid, parent,
/// time)` rows; `None` when `root` is not among them.
fn tree_sum(rows: &[(u32, u32, u64)], root: u32) -> Option<u64> {
    let mut sum = rows.iter().find(|r| r.0 == root)?.2;
    let mut todo = vec![root];
    let mut seen = vec![root];
    while let Some(p) = todo.pop() {
        for r in rows.iter().filter(|r| r.1 == p) {
            if seen.contains(&r.0) {
                continue;
            }
            seen.push(r.0);
            todo.push(r.0);
            sum += r.2;
        }
    }
    Some(sum)
}

fn kill_tree(child: &mut Child) {
    if cfg!(windows)
        && let Ok(mut tk) = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    {
        // taskkill itself gets 30 seconds: a stop must never hang.
        let start = Instant::now();
        while matches!(tk.try_wait(), Ok(None)) && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = tk.kill();
        let _ = tk.wait();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The last `n` lines of a log file, for a refusal message.
pub fn tail(log: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let from = lines.len().saturating_sub(n);
    lines[from..].join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("unit-tmp")
            .join(name)
    }

    #[test]
    fn output_within_stops_a_command_at_its_timeout() {
        let mut c = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        c.current_dir(env!("CARGO_MANIFEST_DIR"));
        let start = Instant::now();
        let out = output_within(c, Some(Duration::from_secs(1)), &scratch("timeout")).unwrap();
        assert!(out.is_none());
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn output_within_does_not_wait_for_a_child_left_running() {
        // A command that starts a process holding its output open and
        // exits at once (a pipe would wait the 30 s for it).
        if cfg!(windows) {
            return;
        }
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 30 & echo answered"]);
        let start = Instant::now();
        let out = output_within(c, Some(Duration::from_secs(20)), &scratch("left"))
            .unwrap()
            .unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "answered");
    }

    #[test]
    fn a_process_trees_cpu_is_its_own_and_its_childrens() {
        let rows = [
            (1, 0, 5),
            (10, 1, 2),
            (11, 10, 3),
            (20, 0, 100),
            (12, 11, 1),
        ];
        assert_eq!(tree_sum(&rows, 10), Some(6));
        assert_eq!(tree_sum(&rows, 1), Some(11));
        assert_eq!(tree_sum(&rows, 99), None);
    }

    #[test]
    fn splits_words_and_quotes() {
        assert_eq!(
            split(r#"pwsh -NoProfile -File "a b/x.ps1""#).unwrap(),
            vec!["pwsh", "-NoProfile", "-File", "a b/x.ps1"]
        );
        assert_eq!(split(r#"x """#).unwrap(), vec!["x", ""]);
        assert!(split("x \"y").is_err());
        assert!(split("   ").is_err());
    }
}
