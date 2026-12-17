//! The ait aiq ships: a project with no ait of its own uses it (after a
//! backup of its tracker), a pin to it wins over the config, and a project
//! running an older ait is told so.

use crate::common::{self, T};

/// A folder holding the ait aiq "ships" in these tests (a copy of the
/// test ait), so nothing is downloaded.
fn shipped(t: &T) -> std::path::PathBuf {
    let d = t.dir.join("shipped");
    std::fs::create_dir_all(&d).unwrap();
    let exe = std::path::Path::new(&common::ait_exe()).to_path_buf();
    let to = d.join(exe.file_name().unwrap());
    std::fs::copy(&exe, &to).unwrap();
    to
}

/// The tenant's config without its own `ait` line.
fn no_own_ait(t: &T) {
    let cfg: String = std::fs::read_to_string(t.cfg())
        .unwrap()
        .lines()
        .filter(|l| !l.starts_with("ait ="))
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(t.cfg(), cfg).unwrap();
}

fn add(t: &T, more: &[&str], home: &std::path::Path, own_exe: bool) -> common::Out {
    let root = t.repo.to_string_lossy().to_string();
    let mut args = vec!["project", "add", root.as_str(), "--name", "demo"];
    args.extend(more);
    let h = home.to_string_lossy().to_string();
    let mut c = t.aiq_cmd(&t.dir, &args, &[("AIQ_TEST_AIT_HOME", &h)]);
    if !own_exe {
        c.env_remove("AIT_EXE");
    }
    common::wait(c.spawn().unwrap())
}

#[test]
fn a_project_with_no_ait_of_its_own_uses_the_one_aiq_ships() {
    // One project ran an old ait of its own whose calls hung (2026-12-16).
    // A project with no ait set uses the one aiq ships, and its tracker is
    // backed up before that ait's first call.
    let t = T::tenant("shipped");
    no_own_ait(&t);
    let exe = shipped(&t);
    let o = add(&t, &[], exe.parent().unwrap(), false);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["ait_from"], "bundled", "{}", o.stdout);
    assert_eq!(std::path::Path::new(o.json["ait"].as_str().unwrap()), exe);
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let moved: Vec<String> = db
        .prepare("SELECT to_state FROM events WHERE kind = 'ait'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(moved, ["switched"], "one backup, once");
    // A second command asks for no second backup.
    add(&t, &[], exe.parent().unwrap(), false);
    let n: i64 = db
        .query_row("SELECT COUNT(*) FROM events WHERE kind = 'ait'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_pin_to_the_shipped_ait_wins_over_the_config_and_ait_exe() {
    // The advice for an older ait, `--ait bundled`, does what it says even
    // when the project's config or AIT_EXE name another ait.
    let t = T::tenant("pinship");
    let exe = shipped(&t);
    let o = add(&t, &["--ait", "bundled"], exe.parent().unwrap(), true);
    assert_eq!(o.code, 0, "{} {}", o.stdout, o.stderr);
    assert_eq!(o.json["ait_from"], "registry", "{}", o.stdout);
    assert_eq!(std::path::Path::new(o.json["ait"].as_str().unwrap()), exe);
}

#[test]
fn a_project_on_an_older_ait_is_told_to_move() {
    // A project whose own ait is older than the one aiq ships is named, with
    // the command that moves it; nothing is moved by itself.
    let t = T::tenant("oldait");
    no_own_ait(&t);
    let cfg = std::fs::read_to_string(t.cfg()).unwrap();
    let slow = format!("ait = \"{}\"\n", common::slowait().display());
    std::fs::write(t.cfg(), slow + &cfg).unwrap();
    let real = common::ait_exe();
    let c = t.cfg().to_string_lossy().to_string();
    let o = t.aiq_env(
        &["status", "--config", &c],
        &[("SLOWAIT_REAL", &real), ("SLOWAIT_VERSION", "0.2.0")],
    );
    let warned = o.json["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w.as_str())
        .find(|w| w.contains("uses ait 0.2.0 (from config), older than the ait aiq ships"))
        .unwrap_or_else(|| panic!("{}", o.stdout))
        .to_string();
    assert!(warned.contains("--ait bundled"), "{warned}");
}
