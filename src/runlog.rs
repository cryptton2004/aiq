//! `<AIQ_HOME>/logs/run.log`: what `aiq run` printed, kept.
//!
//! An unattended `aiq run` (a scheduled task) has no console anyone reads,
//! so the rows of each pass half it emits are also appended here, one JSON
//! line per record (time, project, half, the pass). The log is a diagnostic
//! aid, never needed for aiq to work: if it cannot be written (locked, disk
//! full), aiq goes on. It is bounded: past `MAX_BYTES` the file is rotated
//! to `run.1.log` and `run.2.log`, so at most three files, about 15 MB,
//! are kept. A record over `MAX_RECORD` bytes is cut and says so.

use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_RECORD: usize = 256 * 1024;
const KEEP: usize = 2;

/// One writer at a time across the project threads (append and rotation).
static ONE: Mutex<()> = Mutex::new(());

/// Appends one record; never fails the caller.
pub fn write(project: &str, half: &str, pass: &Value) {
    let Ok(home) = crate::home::dir() else {
        return;
    };
    let dir = home.join("logs");
    let rec = json!({"at_ms": crate::events::now_i64(), "project": project,
        "half": half, "pass": pass});
    let mut line = rec.to_string();
    if line.len() > MAX_RECORD {
        line = json!({"at_ms": rec["at_ms"], "project": project, "half": half,
            "cut": true, "head": line.chars().take(MAX_RECORD / 2).collect::<String>()})
        .to_string();
    }
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = append(&dir, &line);
}

fn append(dir: &Path, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("run.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= MAX_BYTES) {
        rotate(dir)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{line}")
}

/// run.1 becomes run.2 (the oldest is replaced), run becomes run.1. No
/// handle is open on these files here (Windows refuses to rename one).
fn rotate(dir: &Path) -> std::io::Result<()> {
    for i in (1..KEEP).rev() {
        let from = dir.join(format!("run.{i}.log"));
        let to = dir.join(format!("run.{}.log", i + 1));
        if from.exists() {
            let _ = std::fs::remove_file(&to);
            std::fs::rename(&from, &to)?;
        }
    }
    let to = dir.join("run.1.log");
    let _ = std::fs::remove_file(&to);
    std::fs::rename(dir.join("run.log"), to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_rotates_and_keeps_three_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("runlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let big = "x".repeat(1024 * 1024);
        for _ in 0..18 {
            append(&dir, &big).unwrap();
        }
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
        for n in ["run.log", "run.1.log", "run.2.log"] {
            let len = std::fs::metadata(dir.join(n)).unwrap().len();
            assert!(len <= MAX_BYTES + big.len() as u64 + 1, "{n} {len}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
