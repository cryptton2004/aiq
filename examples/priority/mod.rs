//! How the scripted engine and gate were started, for the CPU scenarios.

/// `lowered=<0|1> cores=<AIQ_CORES> threads=<MY_THREADS>` (`-` when unset).
/// Lowered: below normal on Windows, a nice value above 0 elsewhere.
pub fn line() -> String {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".into());
    format!(
        "lowered={} cores={} threads={}",
        u8::from(lowered()),
        var("AIQ_CORES"),
        var("MY_THREADS")
    )
}

/// `key=<SHOP_KEY> name=<SHOP_NAME> set=<SHOP_SET>` (`-` when unset).
pub fn secrets() -> String {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "-".into());
    format!(
        "key={} name={} set={}",
        var("SHOP_KEY"),
        var("SHOP_NAME"),
        var("SHOP_SET")
    )
}

#[cfg(windows)]
fn lowered() -> bool {
    winsafe::HPROCESS::GetCurrentProcess()
        .GetPriorityClass()
        .is_ok_and(|p| p == winsafe::co::PRIORITY_CLASS::BELOW_NORMAL)
}

#[cfg(not(windows))]
fn lowered() -> bool {
    // After the command's `)`: the state is field 3 and nice is field 19.
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1.to_string();
            rest.split_whitespace().nth(16)?.parse::<i32>().ok()
        })
        .is_some_and(|n| n > 0)
}
