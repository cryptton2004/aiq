//! Windows memory, commit, free disk and the UTC offset, read inside aiq
//! (systemstat, time) instead of by PowerShell. Each read is an `Err` when
//! the OS refused, never zeros.

use systemstat::{Platform, System};

/// `(physical total, physical free, commit limit, commit free)` in bytes.
pub fn memory() -> Result<(u64, u64, u64, u64), String> {
    let m = System::new().memory().map_err(|e| e.to_string())?;
    let p = m.platform_memory;
    Ok((
        p.total_phys.as_u64(),
        p.avail_phys.as_u64(),
        p.total_pagefile.as_u64(),
        p.avail_pagefile.as_u64(),
    ))
}

/// Every mounted volume as `(mount point, bytes free to aiq)`.
pub fn mounts() -> Result<Vec<(String, u64)>, String> {
    let ms = System::new().mounts().map_err(|e| e.to_string())?;
    Ok(ms
        .into_iter()
        .map(|m| (m.fs_mounted_on, m.avail.as_u64()))
        .collect())
}

/// The local UTC offset now as `+HH:MM`.
pub fn utc_offset() -> Result<String, String> {
    let o = time::UtcOffset::current_local_offset().map_err(|e| e.to_string())?;
    Ok(crate::telemetry::offset_text(o.whole_seconds()))
}
