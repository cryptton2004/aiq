//! A project says when a red is its machine's, not the change's: by the
//! gate's own `environment.txt`, or by words in its config. Neither red is
//! charged; the issue waits and is gated again.

use crate::common::{self, T};

fn row<'a>(o: &'a common::Out, id: &str) -> &'a serde_json::Value {
    o.json["issues"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["issue"] == id))
        .unwrap_or_else(|| panic!("no row for {id}: {}", o.stdout))
}

#[test]
fn a_red_the_gate_reports_as_the_machines_is_not_charged() {
    let t = T::tenant("machinered");
    std::fs::write(
        t.ctl(),
        "exit 1\nfail Cart.Adds\nmachine the build agent lost its network\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Cart", &[("c.txt", "c\n")], &["test:Cart.Adds"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["state"], "waiting", "{}", o.stdout);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert!(
        r["reason"]
            .as_str()
            .unwrap_or("")
            .contains("the build agent lost its network"),
        "{}",
        o.stdout
    );
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
    let red = &t.events(&id, "gate", "red")[0];
    assert_eq!(red["class"], "environment", "{red}");
}

#[test]
fn a_red_naming_a_projects_machine_words_is_not_charged() {
    let t = T::tenant("machinewords");
    let mut cfg = std::fs::read_to_string(t.cfg()).unwrap();
    cfg.push_str("environment_words = lock held, , timeout dialing\n");
    std::fs::write(t.cfg(), cfg).unwrap();
    std::fs::write(
        t.ctl(),
        "exit 1\nsay   FAIL   Tests (0:12, exit 1)\nsay === Tests: FAIL; the last lines ===\n\
         say error: cache LOCK HELD by another run\n",
    )
    .unwrap();
    let (id, _) = t.reviewed("Shop", &[("s.txt", "s\n")], &["test:Shop.Opens"]);
    let o = t.aiq_cfg(&["tick"]);
    let r = row(&o, &id);
    assert_eq!(r["cause"], "gate-environment", "{}", o.stdout);
    assert_eq!(t.issue(&id)["issue"]["state"], "in_review");
}
