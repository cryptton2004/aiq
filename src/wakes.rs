//! Wakes written into a blocked reason (`... wake: <ID> done`) are checked
//! on every scheduling pass, not only when `<ID>` changed: an issue stayed
//! blocked for days after the issue it named was done. The condition is
//! git's: `<ID>` has landed on main ([`crate::landed::on_main`]). A wake on
//! an issue that was dropped or does not exist goes to the owner.

use crate::ait::Ait;
use crate::config::{Config, Repo};
use crate::error::Result;
use crate::events;
use crate::landed::OnMain;
use serde_json::{Value, json};

/// The issue a blocked reason wakes on, unless it wakes the owner: the
/// first id after its last `wake:`.
pub fn target(reason: &str) -> Option<String> {
    let (_, rest) = reason.rsplit_once("wake:")?;
    let rest = rest.trim();
    if rest.starts_with("owner") {
        return None;
    }
    crate::waits::issue_ids(rest).into_iter().next()
}

/// One pass over the blocked issues of `ov` (the pass's overview).
pub fn pass(ait: &Ait, repo: &Repo, cfg: &Config, ov: &Value) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    for i in crate::overview::issues(ov, "blocked") {
        let id = i["id"].as_str().unwrap_or("");
        let Some(on) = target(i["reason"].as_str().unwrap_or("")) else {
            continue;
        };
        // One issue's error never stops the pass.
        match wake(ait, repo, cfg, id, &on) {
            Ok(Some(r)) => rows.push(r),
            Ok(None) => {}
            Err(e) => rows.push(json!({"issue": id, "state": "wake_error", "reason": e.message})),
        }
    }
    Ok(rows)
}

fn wake(ait: &Ait, repo: &Repo, cfg: &Config, id: &str, on: &str) -> Result<Option<Value>> {
    {
        let state = match ait.show(on) {
            Ok(t) => t["issue"]["state"].as_str().unwrap_or("").to_string(),
            Err(_) => String::new(),
        };
        if matches!(state.as_str(), "" | "dropped") {
            let gone = if state.is_empty() {
                "does not exist"
            } else {
                "was dropped"
            };
            let why = format!("it waited for {on}, which {gone} wake: owner");
            ait.state(id, "blocked", &why)?;
            events::append(
                repo,
                Some(id),
                "wake",
                "owner",
                json!({"on": on, "reason": why}),
            )?;
            return Ok(Some(
                json!({"issue": id, "state": "blocked", "reason": why}),
            ));
        }
        let landed = crate::landed::on_main(repo, cfg, on, &state)?;
        if !matches!(landed, OnMain::Yes(_)) {
            return Ok(None);
        }
        let why = format!("woken: {on} is {state} and {}", landed.words());
        ait.state(id, "ready", &why)?;
        ait.note(id, &why)?;
        events::append(
            repo,
            Some(id),
            "wake",
            "woken",
            json!({"on": on, "reason": why}),
        )?;
        Ok(Some(json!({"issue": id, "state": "woken", "reason": why})))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_wake_names_an_issue_or_the_owner() {
        use super::target;
        assert_eq!(
            target("waits on X wake: APP-1-02 done").as_deref(),
            Some("APP-1-02")
        );
        assert_eq!(
            target("blocked 5 d wake: APP-9-10 landed.").as_deref(),
            Some("APP-9-10")
        );
        assert_eq!(target("build stopped twice: x wake: owner"), None);
        assert_eq!(target("no wake here"), None);
        // The last wake counts: a reason that quotes an older one.
        assert_eq!(target("was wake: APP-1-01 done; now wake: owner"), None);
    }
}
