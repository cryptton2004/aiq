//! The skills a kind of job names are found where Claude Code says they
//! are, and one this PC does not have is said once.

use crate::common::{self, T};
use serde_json::json;

/// A project whose reviewer is named claude, so its reviews load skills.
fn tenant(name: &str) -> T {
    let t = T::tenant(name);
    let bin = t.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let claude = bin.join(format!("claude{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(common::testengine(), &claude).unwrap();
    t.with_engine(&format!(
        "workers = 1\nskills.build = none\nskills.verify = tools:lint\n\
         verify.claude = \"{}\" \"{}\" --model {{model}}\n",
        claude.display(),
        t.dir.join("engine.ctl").display()
    ));
    t
}

/// Lands one issue; its review's engine call.
fn land(t: &T, file: &str) -> String {
    std::fs::write(
        t.dir.join("engine.ctl"),
        format!(
            "build write {file} x\nbuild commit\nbuild check test:Door.Opens\nverify verdict pass\n"
        ),
    )
    .unwrap();
    let id = t.ready(file, "it holds");
    t.tick_until(&[], |_| t.issue(&id)["issue"]["state"] == "done");
    t.engine_calls()
        .into_iter()
        .rfind(|c| !c.contains("session=aiq-build-"))
        .unwrap()
}

fn skills_events(t: &T) -> Vec<String> {
    let db = rusqlite::Connection::open(t.dir.join("aiqhome").join("aiq.db")).unwrap();
    let mut st = db
        .prepare("SELECT to_state FROM events WHERE kind = 'skills' ORDER BY seq")
        .unwrap();
    st.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A plugin update changed a folder name and every job after it ran without
/// its skill, one event each and nothing for the owner.
#[test]
fn a_skill_this_pc_lacks_is_said_once_until_it_is_there() {
    let t = tenant("skillgone");
    for file in ["a.txt", "b.txt"] {
        let call = land(&t, file);
        assert!(call.contains("--disable-slash-commands"), "{call}");
        assert!(!call.contains("Skill"), "{call}");
        assert!(!call.contains("--plugin-dir"), "{call}");
    }
    assert_eq!(skills_events(&t), ["missing"]);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["missing_skills"][0]["skills"], json!(["tools:lint"]));
    assert!(
        s.stdout.contains("set skills.verify = none"),
        "{}",
        s.stdout
    );

    // Installed, in a folder only Claude Code's own list names.
    let home = t.dir.join("claude");
    let at = home.join("elsewhere/x7");
    std::fs::create_dir_all(at.join("skills/lint")).unwrap();
    std::fs::write(
        at.join("skills/lint/SKILL.md"),
        "---\nname: lint\ndescription: Lint it.\n---\n",
    )
    .unwrap();
    std::fs::write(
        home.join("plugin-list.json"),
        json!([{"id": "tools@market", "version": "1.0.0", "enabled": true, "installPath": at}])
            .to_string(),
    )
    .unwrap();
    let call = land(&t, "c.txt");
    let plugins = call.split("--plugin-dir ").nth(1).unwrap();
    let plugins = plugins.split(' ').next().unwrap();
    let lint = std::path::Path::new(plugins).join("tools/skills/lint/SKILL.md");
    assert!(lint.is_file(), "{call}");
    assert_eq!(skills_events(&t), ["missing", "found"]);
    let s = t.aiq_cfg(&["status"]);
    assert_eq!(s.json["missing_skills"], json!([]));
}
