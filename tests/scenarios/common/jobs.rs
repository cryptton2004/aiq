//! The jobs of a scenario, for the message of a wait that ran out: what a
//! slow runner did can't be repeated elsewhere.

use std::path::Path;

/// Every job in a line, in the order they started.
pub fn all(dir: &Path) -> Vec<String> {
    let read = || -> rusqlite::Result<Vec<String>> {
        let c = rusqlite::Connection::open(dir.join("aiqhome").join("aiq.db"))?;
        let mut st = c.prepare(
            "SELECT id || ' ' || kind || ' ' || COALESCE(issue, '') || ' ' || state
             || ' attempt ' || COALESCE(attempt, 0) || ' started ' || started
             || ' ended ' || COALESCE(ended, '') || ' refused by '
             || COALESCE(json_extract(data, '$.refused_by'), '-') || ': '
             || COALESCE(json_extract(data, '$.why'), '') FROM jobs ORDER BY id",
        )?;
        st.query_map([], |r| r.get(0))?.collect()
    };
    read().unwrap_or_else(|e| vec![e.to_string()])
}
