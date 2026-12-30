//! A stand-in for ait in aiq's scenarios (built by `cargo test`, never
//! shipped): it runs the real ait (`SLOWAIT_REAL`) with the same arguments,
//! except that while the file `SLOWAIT_FLAG` exists a `list` or `next`
//! first hangs for 60 seconds, the way a stuck tracker call does. With
//! `SLOWAIT_LOG` set it appends each call's arguments to that file, and
//! with `SLOWAIT_VERSION` set `version` answers that version itself. An
//! `add` or `state` call whose arguments hold the text `SLOWAIT_REFUSE` is
//! refused for good.

#![forbid(unsafe_code)]

use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(log) = std::env::var("SLOWAIT_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
    {
        use std::io::Write;
        let _ = writeln!(f, "{}", args.join(" "));
    }
    if let Ok(v) = std::env::var("SLOWAIT_VERSION")
        && args.first().map(String::as_str) == Some("version")
    {
        println!("{{\"api\":1,\"version\":\"{v}\"}}");
        return;
    }
    if let Ok(text) = std::env::var("SLOWAIT_REFUSE")
        && matches!(args.first().map(String::as_str), Some("add" | "state"))
        && args.join(" ").contains(&text)
    {
        println!(
            "{{\"error\":{{\"code\":\"INVALID_INPUT\",\"message\":\"refused by the test\",\"retryable\":false}}}}"
        );
        std::process::exit(2);
    }
    let slow = std::env::var("SLOWAIT_FLAG")
        .ok()
        .is_some_and(|f| std::path::Path::new(&f).exists());
    if slow && matches!(args.first().map(String::as_str), Some("list" | "next")) {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
    let real = std::env::var("SLOWAIT_REAL").unwrap_or_else(|_| "ait".into());
    let code = Command::new(real)
        .args(&args)
        .status()
        .map(|s| s.code().unwrap_or(1))
        .unwrap_or(1);
    std::process::exit(code);
}
