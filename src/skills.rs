//! Per-role skills: which Claude Code skills each kind of worker job loads.
//!
//! A claude worker otherwise starts with every skill and plugin of the
//! account it runs as (synced from claude.ai, installed, bundled with
//! Claude Code). Each role (`build`, `verify`, `frame`, `refine`, `retro`,
//! `evidence`) gets the skills `skills.<kind>` names (`<plugin>:<skill>`,
//! comma-separated, or `none`), else the defaults below, and nothing else:
//!
//! - **A role with no skills** gets `--disable-slash-commands` (no skill
//!   loads) and no `Skill` tool.
//! - **A role with skills** gets the `Skill` tool and a per-run settings
//!   file (`--settings`) that hides the plugins and skills synced from
//!   claude.ai, the skills bundled with Claude Code and any skill left in
//!   the user's or the project's own skills folder; its skills are copied
//!   into the job's pack as a plugin of the same name, which
//!   `--plugin-dir` loads. Nothing outside the run changes: the owner's own
//!   sessions keep every plugin and skill.
//!
//! The brief names each skill it loads and its limits (`section`); the
//! brief wins wherever a skill says otherwise. A command that already
//! names `--settings`, `--plugin-dir`, `--disable-slash-commands` or
//! `--bare` is left as it is.

use crate::config::{Config, Repo};
use crate::error::{AiqError, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The job kinds a `skills.<kind>` key may name.
pub const ROLES: &[&str] = &[
    "build", "verify", "frame", "refine", "retro", "evidence", "triage",
];

/// The folder in a job's pack that holds its skills and settings.
pub const FOLDER: &str = ".aiq-skills";

/// Skills of Claude Code's own built-in plugins, which `disableBundledSkills`
/// does not remove; turned off by name.
const BUILT_IN: &[&str] = &["design", "doctor", "plugin-authoring"];

/// The skills a role gets when `skills.<kind>` is not set.
pub fn default_for(kind: &str) -> &'static str {
    match kind {
        "build" => "engineering:debug",
        "verify" => "engineering:code-review",
        "frame" => "engineering:testing-strategy",
        _ => "none",
    }
}

/// The skills `skills.<kind>` gives this kind of job (none for `none`).
pub fn names(cfg: &Config, kind: &str) -> Vec<String> {
    let v = cfg.get(&format!("skills.{kind}"), default_for(kind));
    parse(&v)
}

fn parse(v: &str) -> Vec<String> {
    v.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        .map(str::to_string)
        .collect()
}

/// A `skills.<kind>` line is refused unless its kind is a role and each
/// name is `<plugin>:<skill>` or a bare skill name, in plain characters.
pub fn check(key: &str, value: &str) -> Result<()> {
    let kind = key.strip_prefix("skills.").unwrap_or("");
    if !ROLES.contains(&kind) {
        return Err(AiqError::config(format!(
            "{key}: the kind must be one of {}",
            ROLES.join(", ")
        )));
    }
    for n in parse(value) {
        let ok = n.split(':').count() <= 2
            && n.split(':').all(|p| {
                !p.is_empty()
                    && !p.starts_with('.')
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            });
        if !ok {
            return Err(AiqError::config(format!(
                "{key}: '{n}' is not a skill name (write <plugin>:<skill>, or none)"
            )));
        }
    }
    Ok(())
}

/// Claude Code's folder for this user: `CLAUDE_CONFIG_DIR`, else `.claude`
/// in the home folder.
pub fn claude_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    std::env::var_os("USERPROFILE")
        .filter(|d| !d.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|d| !d.is_empty()))
        .map(|h| PathBuf::from(h).join(".claude"))
}

/// What `prepare` put in a job's pack.
#[derive(Debug, Default)]
pub struct Prepared {
    /// Each skill found, with the description its SKILL.md gives.
    pub found: Vec<(String, String)>,
    /// Each skill named but not found on this PC.
    pub missing: Vec<String>,
}

/// Puts this role's skills and its settings file in `<pack>/.aiq-skills`,
/// and records an event when a named skill is not on this PC.
pub fn prepare(
    repo: &Repo,
    cfg: &Config,
    kind: &str,
    issue: &str,
    pack: &Path,
) -> Result<Prepared> {
    let wanted = names(cfg, kind);
    if wanted.is_empty() {
        return Ok(Prepared::default());
    }
    let p = prepare_in(claude_dir().as_deref(), &repo.root, &wanted, pack)?;
    if !p.missing.is_empty() {
        crate::events::append(
            repo,
            (!issue.is_empty()).then_some(issue),
            "skills",
            "missing",
            json!({"kind": kind, "skills": p.missing}),
        )?;
    }
    Ok(p)
}

/// `prepare` with the Claude folder (`base`) and the repository given.
pub fn prepare_in(
    base: Option<&Path>,
    root: &Path,
    wanted: &[String],
    pack: &Path,
) -> Result<Prepared> {
    let dir = pack.join(FOLDER);
    std::fs::create_dir_all(dir.join("plugins"))?;
    let mut out = Prepared::default();
    let mut keep_bare: Vec<String> = Vec::new();
    for name in wanted {
        let at = match name.split_once(':') {
            Some((plugin, skill)) => base.and_then(|b| find(b, plugin, skill)),
            None => bare(base, root, name),
        };
        let Some(src) = at else {
            out.missing.push(name.clone());
            continue;
        };
        if let Some((plugin, skill)) = name.split_once(':') {
            let to = dir.join("plugins").join(plugin);
            std::fs::create_dir_all(to.join(".claude-plugin"))?;
            std::fs::write(
                to.join(".claude-plugin").join("plugin.json"),
                json!({"name": plugin}).to_string(),
            )?;
            copy_dir(&src, &to.join("skills").join(skill))?;
        } else {
            keep_bare.push(name.clone());
        }
        let text = std::fs::read_to_string(src.join("SKILL.md")).unwrap_or_default();
        out.found.push((name.clone(), description(&text)));
    }
    // Every other skill the run would load, turned off by name.
    let mut off = serde_json::Map::new();
    let mut folders: Vec<PathBuf> = vec![root.join(".claude").join("skills")];
    if let Some(b) = base {
        folders.push(b.join("skills"));
    }
    let listed = folders
        .iter()
        .flat_map(|f| subdirs(f))
        .filter(|n| n != "synced");
    for n in BUILT_IN.iter().map(|s| s.to_string()).chain(listed) {
        if !keep_bare.contains(&n) {
            off.insert(n, json!("off"));
        }
    }
    let settings = json!({
        "syncClaudeAiPlugins": false,
        "syncClaudeAiSkills": false,
        "disableBundledSkills": true,
        "skillOverrides": Value::Object(off),
    });
    std::fs::write(dir.join("settings.json"), settings.to_string())?;
    std::fs::write(
        dir.join("found.json"),
        json!({"found": out.found, "missing": out.missing}).to_string(),
    )?;
    Ok(out)
}

/// The folder of `<plugin>:<skill>` under Claude's folder: a plugin synced
/// from claude.ai, else one installed from a marketplace (newest version).
fn find(base: &Path, plugin: &str, skill: &str) -> Option<PathBuf> {
    let has = |p: PathBuf| p.join("SKILL.md").is_file().then_some(p);
    let synced = base.join("plugins").join("synced");
    for bucket in subdirs(&synced) {
        let p = synced.join(bucket).join(plugin).join("skills").join(skill);
        if let Some(p) = has(p) {
            return Some(p);
        }
    }
    let cache = base.join("plugins").join("cache");
    for market in subdirs(&cache) {
        let at = cache.join(market).join(plugin);
        let mut versions = subdirs(&at);
        versions.reverse();
        for v in versions {
            if let Some(p) = has(at.join(v).join("skills").join(skill)) {
                return Some(p);
            }
        }
    }
    None
}

/// A bare skill name: one in the project's `.claude/skills`, else the
/// user's own skills folder. It is kept on, not copied.
fn bare(base: Option<&Path>, root: &Path, name: &str) -> Option<PathBuf> {
    let mut at = vec![root.join(".claude").join("skills").join(name)];
    if let Some(b) = base {
        at.push(b.join("skills").join(name));
    }
    at.into_iter().find(|p| p.join("SKILL.md").is_file())
}

fn subdirs(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    out.sort();
    out
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let target = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// The `description:` line of a SKILL.md's front matter.
fn description(text: &str) -> String {
    text.lines()
        .skip_while(|l| l.trim() != "---")
        .skip(1)
        .take_while(|l| l.trim() != "---")
        .find_map(|l| l.strip_prefix("description:"))
        .map(|d| d.trim().trim_matches('"').to_string())
        .unwrap_or_default()
}

/// When and how this role uses a skill; the brief wins over the skill.
fn guidance(kind: &str, name: &str, description: &str) -> String {
    match (kind, name) {
        ("verify", "engineering:code-review") => {
            "use it as a read-only checklist for the security, correctness and missing edge \
             cases of the diff (and of a finding you test). Everything in this brief still \
             holds: read, do not build or run tests, and skip the skill's own report, verdict \
             and connector steps. Write what it turns up as a `finding:` line here, under the \
             lens it belongs to, or `correctness` for a security flaw, a wrong result or an \
             unhandled edge case."
                .to_string()
        }
        ("build", "engineering:debug") => {
            "use it when a test, the pre-gate check or the reason your work came back fails and \
             the cause is not obvious: reproduce, isolate, find the root cause, then fix it on \
             your branch. Skip its debug report; your commits and the criteria checks are the \
             report."
                .to_string()
        }
        ("frame", "engineering:testing-strategy") => {
            "use it when you split the outcome, to pick for each child the test that proves its \
             criterion. The project's own test rules win over its pyramid and coverage targets; \
             write no test plan, only the lines this brief asks for."
                .to_string()
        }
        _ if description.is_empty() => "use it only where it serves this brief.".to_string(),
        _ => format!("{description} Use it only where it serves this brief."),
    }
}

/// What `prepare` put in this pack (nothing when it put nothing).
pub fn read(pack: &Path) -> Prepared {
    let v: Value = std::fs::read_to_string(pack.join(FOLDER).join("found.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    Prepared {
        found: list("found")
            .iter()
            .map(|p| {
                let s = |i: usize| p[i].as_str().unwrap_or("").to_string();
                (s(0), s(1))
            })
            .collect(),
        missing: list("missing")
            .iter()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect(),
    }
}

/// The brief's skills section for the job whose pack is `pack`: each skill
/// it loads, when to use it and its limits. Empty when the command does not
/// load them (another engine, or a command that sets its own skills).
pub fn section(kind: &str, pack: &Path, words: &[String]) -> String {
    text(kind, &read(pack), words)
}

fn text(kind: &str, p: &Prepared, words: &[String]) -> String {
    let loads = words
        .iter()
        .any(|w| w.replace('\\', "/").ends_with(&format!("{FOLDER}/plugins")));
    if !loads || p.found.is_empty() {
        return String::new();
    }
    let mut t = String::from(
        "\n## Skills\n\nThis job loads only these skills (the Skill tool). This brief wins \
         wherever a skill says otherwise.\n\n",
    );
    for (name, d) in &p.found {
        t.push_str(&format!("- `{name}`: {}\n", guidance(kind, name, d)));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("unit-skills")
            .join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn skill(dir: &Path, desc: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: x\ndescription: {desc}\n---\n\n# body\n"),
        )
        .unwrap();
    }

    #[test]
    fn each_role_has_its_defaults_and_none_means_none() {
        let c =
            Config::from_text("skills.verify = none\nskills.retro = engineering:debug\n").unwrap();
        assert_eq!(names(&c, "build"), ["engineering:debug"]);
        assert!(names(&c, "verify").is_empty());
        assert_eq!(names(&c, "frame"), ["engineering:testing-strategy"]);
        assert_eq!(names(&c, "retro"), ["engineering:debug"]);
        assert!(names(&c, "refine").is_empty() && names(&c, "evidence").is_empty());
        assert!(check("skills.verify", "engineering:code-review, none").is_ok());
        assert!(check("skills.review", "none").is_err());
        assert!(check("skills.build", "../x:y").is_err());
        assert!(check("skills.build", "a:b:c").is_err());
    }

    #[test]
    fn only_the_named_skills_are_copied_and_everything_else_is_turned_off() {
        let d = scratch("copy");
        let base = d.join("claude");
        let synced = base.join("plugins/synced/bucket1/engineering/skills");
        skill(&synced.join("code-review"), "Review code changes.");
        skill(&synced.join("debug"), "Debug.");
        skill(
            &base.join("plugins/cache/market/tools/1.0.0/skills/lint"),
            "old",
        );
        skill(
            &base.join("plugins/cache/market/tools/2.0.0/skills/lint"),
            "Lint it.",
        );
        skill(&base.join("skills/mine"), "Mine.");
        let root = d.join("repo");
        skill(&root.join(".claude/skills/house"), "House style.");
        let pack = d.join("pack");
        let want: Vec<String> = [
            "engineering:code-review",
            "tools:lint",
            "house",
            "design:gone",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let p = prepare_in(Some(&base), &root, &want, &pack).unwrap();
        assert_eq!(read(&pack).found, p.found);
        let names: Vec<&str> = p.found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["engineering:code-review", "tools:lint", "house"]);
        assert_eq!(p.found[1].1, "Lint it.");
        assert_eq!(p.missing, ["design:gone"]);
        let plugins = pack.join(FOLDER).join("plugins");
        assert!(
            plugins
                .join("engineering/skills/code-review/SKILL.md")
                .is_file()
        );
        assert!(!plugins.join("engineering/skills/debug").exists());
        assert!(
            plugins
                .join("engineering/.claude-plugin/plugin.json")
                .is_file()
        );
        let s: Value = serde_json::from_str(
            &std::fs::read_to_string(pack.join(FOLDER).join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(s["syncClaudeAiPlugins"], false);
        assert_eq!(s["syncClaudeAiSkills"], false);
        assert_eq!(s["disableBundledSkills"], true);
        assert_eq!(s["skillOverrides"]["mine"], "off");
        assert_eq!(s["skillOverrides"]["doctor"], "off");
        // A bare skill the role names stays on.
        assert!(s["skillOverrides"].get("house").is_none(), "{s}");
    }

    #[test]
    fn the_brief_names_each_loaded_skill_with_its_limits() {
        let p = Prepared {
            found: vec![("engineering:code-review".into(), "Review.".into())],
            missing: vec![],
        };
        let words: Vec<String> = [
            "claude",
            "--plugin-dir",
            "C:\\l\\7\\pack\\.aiq-skills\\plugins",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let t = text("verify", &p, &words);
        assert!(
            t.contains("`engineering:code-review`: use it as a read-only checklist"),
            "{t}"
        );
        assert!(t.contains("This brief wins"), "{t}");
        // Another engine, or a command with its own skills: no section.
        assert_eq!(text("verify", &p, &["codex".to_string()]), "");
        let other = Prepared {
            found: vec![("tools:lint".into(), "Lint it.".into())],
            missing: vec![],
        };
        assert!(text("retro", &other, &words).contains("`tools:lint`: Lint it. Use it only"));
    }
}
