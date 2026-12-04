//! A stand-in for ait in aiq's scenarios (built by `cargo test`, never
//! shipped): it runs the real ait (`SLOWAIT_REAL`) with the same arguments,
//! except that while the file `SLOWAIT_FLAG` exists a `list` or `next`
//! first hangs for 60 seconds, the way a stuck tracker call does.

#![forbid(unsafe_code)]

use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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
