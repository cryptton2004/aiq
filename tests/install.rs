//! `aiq install`, `aiq status`, the config file and the project registry.
//!
//! S3 merged the eight S1 tests of this file into three (every assertion
//! kept) so the restart scenarios fit the cap of 30 (AGENTS.md §5).

mod common;
use common::T;

#[test]
fn install_adds_the_gate_worktree_once_and_status_shows_it() {
    let t = T::new("install");
    // Before install: status of a fresh repository.
    let o = t.aiq(&["status"]);
    assert_eq!(o.code, 0);
    assert_eq!(o.json["main"]["sha"], t.main_sha());
    assert_eq!(o.json["main"]["subject"], "init");
    assert_eq!(o.json["gate_worktree"]["present"], false);
    assert_eq!(o.json["queue"], serde_json::json!([]));
    assert_eq!(o.json["run"]["stale"], true, "no aiq run has ticked yet");
    let checkout = o.json["checkout"].as_str().unwrap();
    assert_eq!(
        std::fs::canonicalize(checkout).unwrap(),
        std::fs::canonicalize(&t.repo).unwrap()
    );

    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["created"], true);
    assert!(
        o.json["scheduled_task"]
            .as_str()
            .unwrap()
            .contains("-AtLogOn")
    );
    let gate = t.dir.join("game.worktrees").join("gate");
    assert!(gate.join("a.txt").exists());
    // Detached at main; the owner's checkout is still on main.
    assert_eq!(t.git_in(&gate, &["rev-parse", "HEAD"]), t.main_sha());
    assert_eq!(t.git_in(&gate, &["branch", "--show-current"]), "");
    assert_eq!(t.git(&["branch", "--show-current"]), "main");

    let again = t.aiq(&["install"]);
    assert_eq!(again.code, 0);
    assert_eq!(again.json["created"], false);
    assert_eq!(t.aiq(&["status"]).json["gate_worktree"]["present"], true);
    // One line for a SessionStart hook: here, that aiq run never ticked.
    let o = t.aiq(&["status", "--line"]);
    assert_eq!(o.code, 0);
    assert!(
        o.json["line"]
            .as_str()
            .unwrap()
            .ends_with("aiq run has never ticked"),
        "{}",
        o.stdout
    );

    // A config file sets the worktree folder; an occupied folder is refused.
    let t = T::new("cfg");
    t.write(
        "tools/aiq/default.cfg",
        "# aiq config\nworktrees = ../wts\nengine.claude = claude -p\n",
    );
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(t.dir.join("wts").join("gate").join("a.txt").exists());
    let t = T::new("occupied");
    std::fs::create_dir_all(t.dir.join("game.worktrees").join("gate")).unwrap();
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 4);
    assert_eq!(o.json["error"]["code"], "REFUSED");
}

#[test]
fn bad_config_and_usage_exit_2() {
    let t = T::new("badcfg");
    t.write("tools/aiq/default.cfg", "mian_branch = main\n");
    let o = t.aiq(&["status"]);
    assert_eq!(o.code, 2);
    assert_eq!(o.json["error"]["code"], "CONFIG");
    assert!(
        o.json["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mian_branch")
    );

    let t = T::new("usage");
    assert_eq!(t.aiq(&["status", "--config", "missing.cfg"]).code, 2);
    let empty = t.dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let o = t.aiq_in(&empty, &["status", "--repo", &empty.to_string_lossy()]);
    assert_eq!(o.code, 2, "{}", o.stdout);
    assert_eq!(t.aiq(&["frobnicate"]).code, 2);
    assert_eq!(t.aiq(&["status", "--bogus"]).code, 2);
    let v = t.aiq(&["version"]).json;
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    // The contract a client checks before it relies on anything optional.
    assert_eq!(v["api"], 1, "{v}");
    assert!(v["schema"].as_u64().is_some_and(|s| s > 0), "{v}");
    assert!(
        v["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == "serve")),
        "{v}"
    );
}

#[test]
fn projects_are_registered_and_reached_by_name() {
    let t = T::new("registry");
    let root = t.repo.to_string_lossy().to_string();
    let o = t.aiq(&["project", "add", &root, "--name", "game", "--weight", "2"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let o = t.aiq(&["project", "list"]);
    assert_eq!(o.json["projects"][0]["name"], "game");
    assert_eq!(o.json["projects"][0]["weight"], 2);
    // From anywhere, by name; status names the project.
    let o = t.aiq_in(&t.dir, &["status", "--project", "game"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["project"], "game");
    // Silence is never success: with no aiq run ticking, other commands
    // in a registered project warn on stderr.
    let o = t.aiq_in(&t.dir, &["marker", "list", "--project", "game"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(
        o.stderr.contains("WARNING: aiq run has never ticked"),
        "{}",
        o.stderr
    );
    assert_eq!(t.aiq_in(&t.dir, &["status", "--project", "nope"]).code, 3);
    // The same folder under another name is refused.
    let o = t.aiq(&["project", "add", &root, "--name", "other"]);
    assert_eq!(o.code, 4, "{}", o.stdout);
}
