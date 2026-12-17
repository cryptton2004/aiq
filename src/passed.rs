//! The tests a gate passed, stored as ids into `test_keys` (one row per
//! project and key) instead of the whole list per gate: a project with
//! thousands of tests stored every name again with every gate.
//! `gates.passed_keys` holds `{"ids":[...]}`, or a plain JSON list in a
//! row written before; [`decode`] reads both.

use crate::db::{self, Db};
use crate::error::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::HashMap;

/// kv key (project `*`): set once no old row is left.
const CONVERTED: &str = "passed_ids";
/// Old rows converted per call of [`convert_some`].
pub const BATCH: usize = 10;

/// `keys` as stored in `gates.passed_keys` for `project`, inside the
/// caller's write; new keys get ids. No test is `[]`, as before.
pub fn encode(c: &Connection, project: &str, keys: &[String]) -> Result<String> {
    if keys.is_empty() {
        return Ok("[]".to_string());
    }
    let mut known = known(c, project)?;
    let ids = intern(c, project, keys, &mut known)?;
    Ok(json!({"ids": ids}).to_string())
}

/// Every key `project` has an id for, read at once.
fn known(c: &Connection, project: &str) -> Result<HashMap<String, i64>> {
    c.prepare_cached("SELECT key, id FROM test_keys WHERE project = ?1")
        .db()?
        .query_map(params![project], |r| Ok((r.get(0)?, r.get(1)?)))
        .db()?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .db()
}

fn intern(
    c: &Connection,
    project: &str,
    keys: &[String],
    known: &mut HashMap<String, i64>,
) -> Result<Vec<i64>> {
    let mut ids = Vec::with_capacity(keys.len());
    for k in keys {
        if let Some(id) = known.get(k) {
            ids.push(*id);
            continue;
        }
        c.execute(
            "INSERT INTO test_keys(project, key) VALUES (?1, ?2)",
            params![project, k],
        )
        .db()?;
        let id = c.last_insert_rowid();
        known.insert(k.clone(), id);
        ids.push(id);
    }
    Ok(ids)
}

/// The keys `stored` (a `passed_keys` value) names, in their order. An id
/// that names no key of `project` is left out.
pub fn decode(c: &Connection, project: &str, stored: &str) -> Result<Vec<String>> {
    let Ok(v) = serde_json::from_str::<Value>(stored) else {
        return Ok(Vec::new());
    };
    if let Some(list) = v.as_array() {
        return Ok(list
            .iter()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect());
    }
    if v["ids"].as_array().is_none_or(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let mut st = c
        .prepare_cached(
            "SELECT t.key FROM json_each(?2) j JOIN test_keys t
             ON t.id = j.value AND t.project = ?1 ORDER BY j.key",
        )
        .db()?;
    st.query_map(params![project, v["ids"].to_string()], |r| r.get(0))
        .db()?
        .collect::<rusqlite::Result<Vec<String>>>()
        .db()
}

/// Whether `stored` names no test.
pub fn is_empty(stored: &str) -> bool {
    match serde_json::from_str::<Value>(stored) {
        Ok(Value::Array(a)) => a.is_empty(),
        Ok(v) => v["ids"].as_array().is_none_or(Vec::is_empty),
        Err(_) => true,
    }
}

/// Converts up to [`BATCH`] gate rows still holding a whole list, each in
/// its own short write that changes the row only if it still holds that
/// list (a gate run meanwhile wins). Returns how many it converted; once
/// none is left it is never looked for again.
pub fn convert_some(c: &Connection) -> Result<usize> {
    if db::kv_get(c, "*", CONVERTED)?.is_some() {
        return Ok(0);
    }
    let rows: Vec<(String, String, String)> = c
        .prepare(
            "SELECT project, tree, passed_keys FROM gates
             WHERE passed_keys LIKE '[_%' LIMIT ?1",
        )
        .db()?
        .query_map(params![BATCH as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    if rows.is_empty() {
        db::kv_set(c, "*", CONVERTED, &crate::events::now_i64().to_string())?;
        return Ok(0);
    }
    let mut done = 0;
    for (project, tree, old) in rows {
        let keys = decode(c, &project, &old)?;
        db::write(c, |c| {
            let new = encode(c, &project, &keys)?;
            done += c
                .execute(
                    "UPDATE gates SET passed_keys = ?1
                     WHERE project = ?2 AND tree = ?3 AND passed_keys = ?4",
                    params![new, project, tree, old],
                )
                .db()?;
            Ok(())
        })?;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn keys_round_trip_as_ids_and_old_lists_still_read() -> Result<()> {
        let c = db::memory()?;
        let a = encode(&c, "p", &keys(&["T.B", "T.A", "T.B"]))?;
        assert_eq!(decode(&c, "p", &a)?, keys(&["T.B", "T.A", "T.B"]));
        // The same key in another project is its own row.
        let b = encode(&c, "q", &keys(&["T.A"]))?;
        assert_eq!(decode(&c, "q", &b)?, keys(&["T.A"]));
        assert_ne!(b, encode(&c, "p", &keys(&["T.A"]))?);
        assert_eq!(decode(&c, "p", r#"["Old.One"]"#)?, keys(&["Old.One"]));
        assert!(decode(&c, "p", "")?.is_empty());
        assert_eq!(encode(&c, "p", &[])?, "[]");
        assert!(is_empty("[]") && is_empty("") && !is_empty(&a));
        Ok(())
    }

    #[test]
    fn old_rows_are_converted_a_batch_at_a_time_and_read_the_same() -> Result<()> {
        let c = db::memory()?;
        c.execute(
            "INSERT INTO gates(project, tree, base_main, members, result, passed_keys,
                               failed_tests, code, seconds, finished, log, charged)
             VALUES ('p', 't1', 'm', '[]', 'green', '[\"X.One\",\"X.Two\"]', '[]', 0, 1, 1, '', 0)",
            [],
        )
        .db()?;
        assert_eq!(convert_some(&c)?, 1);
        let stored: String = c
            .query_row("SELECT passed_keys FROM gates WHERE tree = 't1'", [], |r| {
                r.get(0)
            })
            .db()?;
        assert!(stored.starts_with("{\"ids\""), "{stored}");
        assert_eq!(decode(&c, "p", &stored)?, keys(&["X.One", "X.Two"]));
        // Nothing left: marked, and never looked for again.
        assert_eq!(convert_some(&c)?, 0);
        assert!(db::kv_get(&c, "*", CONVERTED)?.is_some());
        Ok(())
    }
}
