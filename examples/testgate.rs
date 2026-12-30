//! A scripted gate for aiq's scenario tests (built by `cargo test`, never
//! shipped). Usage: `testgate <control-file>`, or `ctl:<control-file>` for
//! one aiq must not read as a file of the gate.
//!
//! It appends one line to `<control-file>.calls`: the commit it ran on and
//! the cited tests. Then it follows the control file, if present:
//! `exit N` (the exit code, default 0), `fail <key>` (written to
//! failed-tests.txt), `failnow <key>` (written there at once, before the
//! next line), `nopass` (pass no cited test), `passkey <key>` (also pass that key), `redif <path>` (exit 1
//! and fail `<path>` when that file is in the tree it runs on), `redunless
//! <path> <key>` (exit 1 and fail `<key>` unless that file is in the tree),
//! `redwith <path> <key>` (exit 1 and fail `<key>` when that file is in the tree), `redtimes <n> <key>`
//! (exit 1 and fail `<key>` on the first n runs only),
//! `nocite <key>` (exit 1 as a gate that finds no such test, when the
//! criteria cite that key), `times N` (test-times.txt with `Times.T1`..`Times.TN`
//! at `i.5` seconds each, plus lines a reader must skip), `sleep N`
//! (seconds, at most 30, before it ends), `waitfile <path>` (wait, at most
//! 30 s, until that file exists), `say <text>` (a line of the
//! gate's output, as a real gate names its failing step), `machine <why>`
//! (environment.txt: the machine failed, not the change), `machineunless
//! <path> <why>` (the same, and red, where that file is missing). By default every cited test is
//! written to passed-tests.txt. `<control-file>.ait` gets the `AIT_EXE` it
//! was given.
//!
//! `report [old|step]` writes gate-result.json: this run's, one of an
//! earlier run, or one that names another failed step.
//!
//! `testgate --list <file>` stands in for a project's `test_keys`: it
//! prints the file and exits 0, or exits 1 when there is no such file.

#![forbid(unsafe_code)]

mod priority;

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--list") {
        match std::fs::read_to_string(std::env::args().nth(2).unwrap_or_default()) {
            Ok(text) => {
                print!("{text}");
                return;
            }
            Err(_) => std::process::exit(1),
        }
    }
    let ctl = std::env::args().nth(1).unwrap_or_default();
    let ctl = PathBuf::from(ctl.strip_prefix("ctl:").unwrap_or(&ctl));
    let results = PathBuf::from(std::env::var("GATE_RESULTS_DIR").unwrap_or_default());
    let cited = std::env::var("GATE_CITED_TESTS").unwrap_or_default();
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let mut calls_path = ctl.clone().into_os_string();
    calls_path.push(".calls");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(PathBuf::from(calls_path))
    {
        let _ = writeln!(f, "head={head} cited={cited}");
    }
    let mut scopes = ctl.clone().into_os_string();
    scopes.push(".scopes");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(PathBuf::from(scopes))
    {
        let _ = writeln!(f, "{}", std::env::var("GATE_SCOPE").unwrap_or_default());
    }
    let mut cpu_path = ctl.clone().into_os_string();
    cpu_path.push(".cpu");
    let _ = std::fs::write(PathBuf::from(cpu_path), priority::line());
    let mut secrets = ctl.clone().into_os_string();
    secrets.push(".secrets");
    let _ = std::fs::write(PathBuf::from(secrets), priority::secrets());
    let mut ait_path = ctl.clone().into_os_string();
    ait_path.push(".ait");
    let _ = std::fs::write(
        PathBuf::from(ait_path),
        std::env::var("AIT_EXE").unwrap_or_default(),
    );
    let script = std::fs::read_to_string(&ctl).unwrap_or_default();
    let mut code = 0;
    let mut pass = true;
    let mut report: Option<String> = None;
    let mut scope = String::new();
    let mut failed = Vec::new();
    let mut extra: Vec<String> = Vec::new();
    for l in script.lines() {
        if let Some(text) = l.strip_prefix("say ") {
            println!("{text}");
            continue;
        }
        // `machineunless <path> <why>`: only where that file is missing, red.
        if let Some((p, why)) = l
            .strip_prefix("machineunless ")
            .and_then(|r| r.split_once(' '))
        {
            if !std::path::Path::new(p).exists() {
                let _ = std::fs::create_dir_all(&results);
                let _ = std::fs::write(results.join("environment.txt"), format!("{why}\n"));
                code = 1;
            }
            continue;
        }
        if let Some(why) = l.strip_prefix("machine ") {
            let _ = std::fs::create_dir_all(&results);
            let _ = std::fs::write(results.join("environment.txt"), format!("{why}\n"));
            continue;
        }
        let mut w = l.split_whitespace();
        match (w.next(), w.next()) {
            (Some("exit"), Some(n)) => code = n.parse().unwrap_or(1),
            (Some("fail"), Some(k)) => failed.push(k.to_string()),
            (Some("failnow"), Some(k)) => {
                let _ = std::fs::create_dir_all(&results);
                let _ = std::fs::write(results.join("failed-tests.txt"), format!("{k}\n"));
            }
            (Some("nopass"), _) => pass = false,
            (Some("report"), how) => report = Some(how.unwrap_or("whole").to_string()),
            (Some("passkey"), Some(k)) => extra.push(k.to_string()),
            (Some("times"), Some(n)) => {
                let mut t: Vec<String> = (1..=n.parse::<u32>().unwrap_or(0))
                    .map(|i| format!("Times.T{i}\t{i}.5"))
                    .collect();
                // Skipped: no tab, not a number, negative, no key; a key
                // named twice keeps its longest time.
                t.extend(
                    [
                        "no tab here",
                        "Bad.Time\tNaN",
                        "Neg.Time\t-1",
                        "\t3",
                        "Times.T1\t0.1",
                    ]
                    .map(str::to_string),
                );
                let _ = std::fs::write(results.join("test-times.txt"), t.join("\n"));
            }
            (Some("sleep"), Some(n)) => std::thread::sleep(std::time::Duration::from_secs(
                n.parse::<u64>().unwrap_or(1).min(30),
            )),
            (Some("waitfile"), Some(p)) => {
                let start = std::time::Instant::now();
                while !std::path::Path::new(p).exists()
                    && start.elapsed() < std::time::Duration::from_secs(30)
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
            (Some("redif"), Some(p)) if std::path::Path::new(p).exists() => {
                code = 1;
                failed.push(p.to_string());
            }
            (Some("nocite"), Some(k)) if cited.split_whitespace().any(|c| c == k) => {
                code = 1;
                pass = false;
                println!("FAIL Cited tests (exit 1)\n=== Cited tests: FAIL\nno such test: {k}");
            }
            (Some("redwith"), Some(p)) if std::path::Path::new(p).exists() => {
                code = 1;
                failed.push(w.next().unwrap_or(p).to_string());
            }
            (Some("redtimes"), Some(n)) => {
                // Red, failing the key, on the first n runs only.
                let mut f = ctl.clone().into_os_string();
                f.push(".redcount");
                let done: u32 = std::fs::read_to_string(&f)
                    .ok()
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if done < n.parse::<u32>().unwrap_or(0) {
                    let _ = std::fs::write(&f, (done + 1).to_string());
                    code = 1;
                    failed.push(w.next().unwrap_or("Flaky.Test").to_string());
                }
            }
            // `redwithout <a> <b> <key>`: red, failing the key, when file a
            // is in the tree and b is not.
            (Some("redwithout"), Some(a)) => {
                let b = w.next().unwrap_or("");
                if std::path::Path::new(a).exists() && !std::path::Path::new(b).exists() {
                    code = 1;
                    failed.push(w.next().unwrap_or("Some.Test").to_string());
                }
            }
            // `redfull <path> <key>`: red, failing the key, when that file is
            // in the tree and every test is asked for (GATE_SCOPE).
            (Some("redfull"), Some(p)) => {
                let all = std::env::var("GATE_SCOPE").is_ok_and(|s| s == "full");
                if all && std::path::Path::new(p).exists() {
                    code = 1;
                    failed.push(w.next().unwrap_or(p).to_string());
                }
            }
            // `ranscope <scope>`: gate-result.json says this ran.
            (Some("ranscope"), Some(s)) => scope = format!("\"scope\":\"{s}\","),
            // `redpair <a> <b> <key>`: red, failing the key, with both files.
            (Some("redpair"), Some(a)) => {
                let b = w.next().unwrap_or("");
                if std::path::Path::new(a).exists() && std::path::Path::new(b).exists() {
                    code = 1;
                    failed.push(w.next().unwrap_or("Some.Test").to_string());
                }
            }
            // `redonrun <n> <key>`: red, failing the key, on the nth run only.
            (Some("redonrun"), Some(n)) => {
                let mut f = ctl.clone().into_os_string();
                f.push(".calls");
                let runs = std::fs::read_to_string(&f).unwrap_or_default();
                if runs.lines().count() == n.parse::<usize>().unwrap_or(0) {
                    code = 1;
                    failed.push(w.next().unwrap_or("Flaky.Test").to_string());
                }
            }
            // `redafter <n> <key>`: red, failing the key, after n good runs.
            (Some("redafter"), Some(n)) => {
                let mut f = ctl.clone().into_os_string();
                f.push(".calls");
                let runs = std::fs::read_to_string(&f).unwrap_or_default();
                if runs.lines().count() > n.parse::<usize>().unwrap_or(0) {
                    code = 1;
                    failed.push(w.next().unwrap_or("Flaky.Test").to_string());
                }
            }
            (Some("redunless"), Some(p)) if !std::path::Path::new(p).exists() => {
                code = 1;
                failed.push(w.next().unwrap_or(p).to_string());
            }
            // `aiq <exe> <args>`: asks aiq that, the answer kept in
            // `<control-file>.aiq`.
            (Some("aiq"), Some(exe)) => {
                let o = Command::new(exe).args(w).arg("--json").output();
                let mut f = ctl.clone().into_os_string();
                f.push(".aiq");
                let _ = std::fs::write(f, o.map(|o| o.stdout).unwrap_or_default());
            }
            _ => {}
        }
    }
    let passed: Vec<&str> = if pass {
        cited
            .split_whitespace()
            .filter(|k| !failed.iter().any(|f| f == k))
            .collect()
    } else {
        Vec::new()
    };
    let mut passed: Vec<String> = passed.iter().map(|s| s.to_string()).collect();
    passed.extend(extra);
    let _ = std::fs::write(results.join("passed-tests.txt"), passed.join("\n"));
    if !failed.is_empty() {
        let _ = std::fs::write(results.join("failed-tests.txt"), failed.join("\n"));
    }
    if let Some(how) = report {
        let var = |k: &str| std::env::var(k).unwrap_or_default();
        let quoted = |l: &[String]| -> String {
            let l: Vec<String> = l.iter().map(|x| format!("\"{x}\"")).collect();
            format!("[{}]", l.join(","))
        };
        let other = if how == "step" { "[\"Package\"]" } else { "[]" };
        let run = if how == "old" {
            "an-earlier-run".to_string()
        } else {
            var("AIQ_GATE_RUN")
        };
        let _ = std::fs::write(
            results.join("gate-result.json"),
            format!(
                "{{{scope}\"run\":\"{run}\",\"tree\":\"{}\",\"failed_tests\":{},\"not_run\":[],\"other_failures\":{other}}}",
                var("AIQ_TREE"),
                quoted(&failed)
            ),
        );
    }
    println!("testgate: exit {code}");
    std::process::exit(code);
}
