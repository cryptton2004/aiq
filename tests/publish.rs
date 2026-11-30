//! S1: unrelated dirt in main's checkout never blocks a publish; dirt on a
//! path the publish changes holds it, names the path, and it lands once the
//! path is clean. Each test runs the real aiq binary on a temporary repo.
//!
//! S3 merged eight S1 tests into two (every assertion kept: one per kind of
//! thing in the way, and one for the refusals' exit codes) so the restart
//! scenarios fit the cap of 30 (AGENTS.md §5).

mod common;
use common::T;

#[test]
fn clean_checkout_publishes_and_updates_the_files() {
    let t = T::new("clean");
    let sha = t.branch_commit("t1", &[("a.txt", "a2\n"), ("new.txt", "n\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["state"], "published");
    assert_eq!(o.json["how"], "ff");
    assert_eq!(t.main_sha(), sha);
    assert_eq!(t.read("a.txt"), "a2\n");
    assert_eq!(t.read("new.txt"), "n\n");
    assert_eq!(t.porcelain(), "");
    // The queue entry is gone once main has the commit.
    assert_eq!(t.git(&["for-each-ref", "refs/aiq/"]), "");
}

#[test]
fn unrelated_dirt_never_blocks_and_is_kept() {
    let t = T::new("unrelated");
    // Unstaged edit, staged edit, untracked file, ignored file: none on a
    // path the publish touches.
    t.write("src/b.txt", "owner edit\n");
    t.write("staged.txt", "staged\n");
    t.git(&["add", "staged.txt"]);
    t.write("notes/todo.md", "untracked\n");
    t.write("run.log", "ignored\n");
    let before = t.porcelain();
    let sha = t.branch_commit("t1", &[("a.txt", "a2\n"), ("docs/x.md", "x\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["state"], "published");
    assert_eq!(t.main_sha(), sha);
    assert_eq!(t.read("a.txt"), "a2\n");
    // The owner's changes are exactly as they were.
    assert_eq!(t.porcelain(), before);
    assert_eq!(t.read("src/b.txt"), "owner edit\n");
    assert_eq!(t.read("notes/todo.md"), "untracked\n");
    assert_eq!(t.read("run.log"), "ignored\n");
}

#[test]
fn overlapping_edit_holds_names_the_path_and_lands_once_gone() {
    let t = T::new("overlap");
    let before_main = t.main_sha();
    t.write("a.txt", "owner edit\n");
    let sha = t.branch_commit("t1", &[("a.txt", "a2\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["state"], "held");
    assert_eq!(o.json["paths"], serde_json::json!(["a.txt"]));
    assert_eq!(t.main_sha(), before_main);
    assert_eq!(t.read("a.txt"), "owner edit\n");

    let s = t.aiq(&["status"]);
    assert_eq!(s.code, 0);
    assert_eq!(s.json["queue"][0]["state"], "held");
    assert_eq!(s.json["queue"][0]["paths"][0], "a.txt");

    // Still held while the edit is there.
    let k = t.aiq(&["tick"]);
    assert_eq!(k.json["results"][0]["state"], "held");
    assert_eq!(t.main_sha(), before_main);

    // The owner drops the edit: the next tick publishes, with no new land.
    t.git(&["checkout", "--", "a.txt"]);
    let k = t.aiq(&["tick"]);
    assert_eq!(k.code, 0, "{}", k.stdout);
    assert_eq!(k.json["results"][0]["state"], "published");
    assert_eq!(t.main_sha(), sha);
    assert_eq!(t.read("a.txt"), "a2\n");
}

#[test]
fn held_publish_holds_the_ones_behind_it() {
    let t = T::new("behind");
    t.write("a.txt", "owner edit\n");
    let first = t.branch_commit("t1", &[("a.txt", "a2\n")]);
    t.git(&["branch", "t2", &first]);
    let wt = t.dir.join("wt2");
    let w = wt.to_string_lossy().to_string();
    t.git(&["worktree", "add", "-q", &w, "t2"]);
    std::fs::write(wt.join("docs.md"), "d\n").unwrap();
    t.git_in(&wt, &["add", "-A"]);
    t.git_in(&wt, &["commit", "-qm", "second"]);
    let second = t.git_in(&wt, &["rev-parse", "HEAD"]);

    assert_eq!(t.aiq(&["land", "t1"]).json["state"], "held");
    let o = t.aiq(&["land", &second]);
    assert_eq!(o.json["state"], "behind");
    assert_eq!(o.json["behind"], first);
    let s = t.aiq(&["status"]);
    assert_eq!(s.json["queue"][1]["state"], "behind");

    t.git(&["checkout", "--", "a.txt"]);
    let k = t.aiq(&["tick"]);
    assert_eq!(k.json["results"][0]["state"], "published");
    assert_eq!(k.json["results"][1]["state"], "published");
    assert_eq!(t.main_sha(), second);
}

#[test]
fn checkout_off_main_moves_only_the_branch() {
    let t = T::new("offmain");
    t.git(&["switch", "-q", "-c", "owner-work"]);
    t.write("a.txt", "owner edit on own branch\n");
    let sha = t.branch_commit("t1", &[("a.txt", "a2\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    assert_eq!(o.json["state"], "published");
    assert_eq!(o.json["how"], "ref");
    assert_eq!(t.main_sha(), sha);
    assert_eq!(t.git(&["branch", "--show-current"]), "owner-work");
    assert_eq!(t.read("a.txt"), "owner edit on own branch\n");
}

#[test]
fn entry_that_main_overtook_is_dropped_on_tick() {
    let t = T::new("overtaken");
    t.write("a.txt", "owner edit\n");
    t.branch_commit("t1", &[("a.txt", "a2\n")]);
    assert_eq!(t.aiq(&["land", "t1"]).json["state"], "held");
    // The owner commits their edit on main instead: the queued commit is no
    // longer a fast-forward, so the tick drops it and says why.
    t.git(&["commit", "-qam", "owner commit"]);
    let k = t.aiq(&["tick"]);
    assert_eq!(k.json["results"][0]["state"], "dropped");
    assert_eq!(t.git(&["for-each-ref", "refs/aiq/"]), "");
}

#[test]
fn landing_twice_queues_once() {
    let t = T::new("twice");
    t.write("a.txt", "owner edit\n");
    t.branch_commit("t1", &[("a.txt", "a2\n")]);
    assert_eq!(t.aiq(&["land", "t1"]).json["queued"], true);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["queued"], false);
    assert_eq!(t.git(&["for-each-ref", "refs/aiq/"]).lines().count(), 1);
}

#[test]
fn works_from_a_linked_worktree() {
    let t = T::new("linked");
    let sha = t.branch_commit("t1", &[("a.txt", "a2\n")]);
    let wt = t.dir.join("elsewhere");
    let w = wt.to_string_lossy().to_string();
    t.git(&["worktree", "add", "-q", "--detach", &w, "main"]);
    let o = t.aiq_in(&wt, &["land", "t1"]);
    assert_eq!(o.json["state"], "published", "{}", o.stdout);
    assert_eq!(t.main_sha(), sha);
    // The owner's checkout (not the linked one) was fast-forwarded.
    assert_eq!(t.read("a.txt"), "a2\n");
}

#[test]
fn anything_of_the_owners_in_the_way_holds_and_is_named() {
    // A staged change on a path the publish changes.
    let t = T::new("staged");
    t.write("src/b.txt", "staged edit\n");
    t.git(&["add", "src/b.txt"]);
    t.branch_commit("t1", &[("src/b.txt", "b2\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["state"], "held");
    assert_eq!(o.json["paths"], serde_json::json!(["src/b.txt"]));

    // An untracked file where the publish adds one.
    let t = T::new("untracked");
    t.write("new.txt", "owner's own\n");
    t.branch_commit("t1", &[("new.txt", "n\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["state"], "held");
    assert_eq!(o.json["paths"], serde_json::json!(["new.txt"]));
    assert_eq!(t.read("new.txt"), "owner's own\n");

    // An ignored file where the publish adds one: git would overwrite it
    // silently, so aiq checks it itself.
    let t = T::new("ignored");
    t.write("bin/tool.log", "local build output\n");
    t.branch_commit(
        "t1",
        &[(".gitignore", "*.log\n"), ("bin/tool.log", "tracked now\n")],
    );
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["state"], "held", "{}", o.stdout);
    assert_eq!(o.json["paths"], serde_json::json!(["bin/tool.log"]));
    assert_eq!(t.read("bin/tool.log"), "local build output\n");

    // A file where the publish adds a folder.
    let t = T::new("filedir");
    t.write("out", "a file named like the new folder\n");
    t.branch_commit("t1", &[("out/x.txt", "x\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["state"], "held");
    assert_eq!(o.json["paths"], serde_json::json!(["out"]));

    // A conflicting merge left paused in the owner's checkout.
    let t = T::new("midmerge");
    let wt = t.dir.join("side");
    let w = wt.to_string_lossy().to_string();
    t.git(&["worktree", "add", "-q", "-b", "side", &w, "main"]);
    std::fs::write(wt.join("a.txt"), "side\n").unwrap();
    t.git_in(&wt, &["commit", "-qam", "side"]);
    t.write("a.txt", "main\n");
    t.git(&["commit", "-qam", "main"]);
    // The merge stops on the conflict (non-zero exit) and leaves MERGE_HEAD.
    let m = t.git_try(&t.repo, &["merge", "side"]);
    assert_ne!(m.code, 0);
    let o = t.git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]);
    assert!(!o.is_empty());
    t.branch_commit("t1", &[("docs/x.md", "x\n")]);
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.json["state"], "held", "{}", o.stdout);
    assert!(
        o.json["reason"]
            .as_str()
            .unwrap()
            .contains("a merge in progress")
    );
}

#[test]
fn refusals_exit_with_what_to_do() {
    // Not a fast-forward of main: exit 4, and NEXT says rebase.
    let t = T::new("noff");
    t.branch_commit("t1", &[("x.txt", "x\n")]);
    t.write("a.txt", "owner commit\n");
    t.git(&["commit", "-qam", "owner commit on main"]);
    let main = t.main_sha();
    let o = t.aiq(&["land", "t1"]);
    assert_eq!(o.code, 4, "{}", o.stdout);
    assert_eq!(o.json["error"]["code"], "NOT_FAST_FORWARD");
    assert!(o.json["error"]["next"].as_str().unwrap().contains("rebase"));
    assert_eq!(t.main_sha(), main);

    // Already on main, and an empty queue: exit 6.
    let t = T::new("nothing");
    let o = t.aiq(&["land", "main"]);
    assert_eq!(o.code, 6);
    assert_eq!(o.json["error"]["code"], "NOTHING_TO_DO");
    assert_eq!(t.aiq(&["tick"]).code, 6);

    // Not a revision: exit 3.
    assert_eq!(t.aiq(&["land", "no-such-branch"]).code, 3);
}
