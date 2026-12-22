//! The colours of aiq's console lines say what they mean: red failed,
//! yellow waits for the owner, green published. They come from the row's
//! state, and never reach a pipe, `--json` or run.log.

use crate::common::{self, Out, T};

const FORCE: &[(&str, &str)] = &[("CLICOLOR_FORCE", "1")];
const RED: &str = "\u{1b}[0m\u{1b}[31m";
const GREEN: &str = "\u{1b}[0m\u{1b}[32m";
const YELLOW: &str = "\u{1b}[0m\u{1b}[33m";

fn has_line(o: &Out, start: &str) -> bool {
    o.stdout.lines().any(|l| l.starts_with(start))
}

fn plain(text: &str) -> bool {
    !text.contains('\u{1b}')
}

#[test]
fn a_run_shows_published_green_and_refused_red() {
    let t = T::tenant("colours");
    std::fs::write(t.ctl(), "redwith bad.txt B.Works\n").unwrap();
    let run = ["run", "--ticks", "1", "--interval", "1"];
    let (a, _) = t.reviewed("Good", &[("good.txt", "g\n")], &["test:A.Works"]);
    let o = t.aiq_text(&run, FORCE);
    assert!(
        has_line(&o, &format!("{GREEN}published {a}")),
        "{}",
        o.stdout
    );
    let (b, _) = t.reviewed("Bad", &[("bad.txt", "b\n")], &["test:B.Works"]);
    let o = t.aiq_text(&run, FORCE);
    assert!(has_line(&o, &format!("{RED}refused {b}")), "{}", o.stdout);
    // A colour another program left behind reaches none of aiq's lines.
    for l in o.stdout.lines().filter(|l| !l.is_empty()) {
        assert!(
            l.starts_with("\u{1b}[0m") && l.ends_with("\u{1b}[0m"),
            "{l}"
        );
    }
    let log = std::fs::read_to_string(t.dir.join("aiqhome").join("logs").join("run.log")).unwrap();
    assert!(log.contains("refused") && plain(&log), "{log}");
}

#[test]
fn a_publish_held_by_the_owners_edit_is_yellow() {
    let t = T::tenant("colourheld");
    t.branch_commit("t1", &[("a.txt", "a2\n")]);
    t.write("a.txt", "owner edit\n");
    let o = t.aiq_text(&["land", "t1"], FORCE);
    assert!(has_line(&o, &format!("{YELLOW}held ")), "{}", o.stdout);
    let o = t.aiq_text(&["tick"], FORCE);
    assert!(has_line(&o, &format!("{YELLOW}held ")), "{}", o.stdout);
}

#[test]
fn pipes_json_and_no_color_carry_no_codes() {
    let t = T::tenant("colourless");
    let bad = ["land", "no-such-commit"];
    let o = t.aiq_text(&bad, FORCE);
    assert!(o.stderr.starts_with(RED), "{}", o.stderr);
    let o = t.aiq_text(&bad, &[]);
    assert!(
        o.stderr.starts_with("aiq: error [NOT_FOUND]"),
        "{}",
        o.stderr
    );
    let o = t.aiq_text(&bad, &[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")]);
    assert!(plain(&o.stderr), "{}", o.stderr);
    let o = t.aiq_env(&bad, FORCE);
    assert_eq!(o.json["error"]["code"], "NOT_FOUND", "{}", o.stdout);
    assert!(plain(&o.stdout), "{}", o.stdout);
    // Nor on the stderr of a --json command: here the warning that no
    // `aiq run` serves this project.
    let root = t.repo.to_string_lossy().to_string();
    let o = t.aiq(&["project", "add", &root, "--name", "demo"]);
    assert_eq!(o.code, 0, "{}", o.stdout);
    let list = ["marker", "list", "--project", "demo"];
    let o = common::wait(t.aiq_cmd(&t.dir, &list, FORCE).spawn().unwrap());
    assert!(
        o.stderr.contains("WARNING: aiq run") && plain(&o.stderr),
        "{}",
        o.stderr
    );
}
