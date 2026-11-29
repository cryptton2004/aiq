//! `aiq install`, `aiq status` and the config file.

mod common;
use common::T;

#[test]
fn install_adds_the_gate_worktree_once() {
    let t = T::new("install");
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["created"], true);
    let gate = t.dir.join("game.worktrees").join("gate");
    assert!(gate.join("a.txt").exists());
    // Detached at main; the owner's checkout is still on main.
    assert_eq!(t.git_in(&gate, &["rev-parse", "HEAD"]), t.main_sha());
    assert_eq!(t.git_in(&gate, &["branch", "--show-current"]), "");
    assert_eq!(t.git(&["branch", "--show-current"]), "main");

    let again = t.aiq(&["install"]);
    assert_eq!(again.code, 0);
    assert_eq!(again.json["created"], false);

    let s = t.aiq(&["status"]);
    assert_eq!(s.json["gate_worktree"]["present"], true);
}

#[test]
fn install_refuses_a_folder_that_is_not_a_worktree() {
    let t = T::new("occupied");
    std::fs::create_dir_all(t.dir.join("game.worktrees").join("gate")).unwrap();
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 4);
    assert_eq!(o.json["error"]["code"], "REFUSED");
}

#[test]
fn status_on_a_fresh_repo() {
    let t = T::new("status");
    let o = t.aiq(&["status"]);
    assert_eq!(o.code, 0);
    assert_eq!(o.json["main"]["sha"], t.main_sha());
    assert_eq!(o.json["main"]["subject"], "init");
    assert_eq!(o.json["gate_worktree"]["present"], false);
    assert_eq!(o.json["queue"], serde_json::json!([]));
    let checkout = o.json["checkout"].as_str().unwrap();
    assert_eq!(
        std::fs::canonicalize(checkout).unwrap(),
        std::fs::canonicalize(&t.repo).unwrap()
    );
}

#[test]
fn config_file_sets_the_worktree_folder() {
    let t = T::new("cfg");
    t.write(
        "tools/aiq/default.cfg",
        "# aiq config\nworktrees = ../wts\nengine.claude = claude -p\n",
    );
    let o = t.aiq(&["install"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert!(t.dir.join("wts").join("gate").join("a.txt").exists());
}

#[test]
fn unknown_config_key_exits_2() {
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
}

#[test]
fn explicit_config_must_exist() {
    let t = T::new("nocfg");
    let o = t.aiq(&["status", "--config", "missing.cfg"]);
    assert_eq!(o.code, 2);
}

#[test]
fn outside_a_repository_exits_2() {
    let t = T::new("norepo");
    let empty = t.dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let o = t.aiq_in(&empty, &["status", "--repo", &empty.to_string_lossy()]);
    assert_eq!(o.code, 2, "{}", o.stdout);
}

#[test]
fn unknown_command_and_option_exit_2() {
    let t = T::new("usage");
    assert_eq!(t.aiq(&["frobnicate"]).code, 2);
    assert_eq!(t.aiq(&["status", "--bogus"]).code, 2);
    assert_eq!(
        t.aiq(&["version"]).json["version"],
        env!("CARGO_PKG_VERSION")
    );
}
