//! Where Claude Code keeps a plugin on this PC. Claude Code itself says so
//! (`claude plugin list --json`); its folder names are its own and change
//! between versions. When it cannot say, the plugins' own `plugin.json`
//! names them.

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The most a listing may take: it runs while jobs are being started.
const LIMIT: Duration = Duration::from_secs(20);
/// How long a listing stands once a skill was not found in it, and one
/// that failed.
const AGAIN: Duration = Duration::from_secs(60);
const AGAIN_FAILED: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Plugin {
    name: String,
    version: String,
    enabled: bool,
    path: PathBuf,
}

type Listings = HashMap<(String, PathBuf), (Instant, Option<Vec<Plugin>>)>;

static LISTED: Mutex<Option<Listings>> = Mutex::new(None);

/// The folder of `<plugin>:<skill>`: as the Claude Code at `program` lists
/// it, else by the plugins' own names under its folder `base`.
pub fn find(
    base: &Path,
    program: Option<&str>,
    scratch: &Path,
    plugin: &str,
    skill: &str,
) -> Option<PathBuf> {
    let Some(program) = program else {
        return by_name(base, plugin, skill, &|_| false);
    };
    let mut at = listed(base, program, scratch, None);
    let mut hit = at.as_deref().map(|l| look(l, plugin, skill));
    if !matches!(hit, Some(Look::At(_))) {
        let old = if at.is_some() { AGAIN } else { AGAIN_FAILED };
        at = listed(base, program, scratch, Some(old));
        hit = at.as_deref().map(|l| look(l, plugin, skill));
    }
    match hit {
        Some(Look::At(p)) => Some(p),
        Some(Look::Off) => None,
        Some(Look::Gone) | None => {
            let off = |d: &Path| {
                let list = at.as_deref().unwrap_or(&[]);
                list.iter().any(|p| !p.enabled && same_dir(&p.path, d))
            };
            by_name(base, plugin, skill, &off)
        }
    }
}

enum Look {
    At(PathBuf),
    /// The owner turned the plugin off, or it has no such skill.
    Off,
    /// Not listed, or its folder is not there.
    Gone,
}

fn look(list: &[Plugin], plugin: &str, skill: &str) -> Look {
    let named: Vec<&Plugin> = list.iter().filter(|p| p.name == plugin).collect();
    if named.is_empty() {
        return Look::Gone;
    }
    let on = named.iter().filter(|p| p.enabled);
    match on.max_by_key(|p| version(&p.version)) {
        None => Look::Off,
        Some(p) if !p.path.is_dir() => Look::Gone,
        Some(p) => match skill_in(&p.path, skill) {
            Some(at) => Look::At(at),
            None => Look::Off,
        },
    }
}

/// This process's listing, made when there is none, or when it is older
/// than `older`.
fn listed(
    base: &Path,
    program: &str,
    scratch: &Path,
    older: Option<Duration>,
) -> Option<Vec<Plugin>> {
    let mut all = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
    let all = all.get_or_insert_with(HashMap::new);
    let key = (program.to_string(), base.to_path_buf());
    if let Some((at, list)) = all.get(&key)
        && older.is_none_or(|o| at.elapsed() < o)
    {
        return list.clone();
    }
    let list = ask(program, scratch);
    all.insert(key, (Instant::now(), list.clone()));
    list
}

fn ask(program: &str, scratch: &Path) -> Option<Vec<Plugin>> {
    let words = [program, "plugin", "list", "--json"].map(str::to_string);
    let c = crate::proc::command(&words, scratch).ok()?;
    let out = crate::proc::output_within(c, Some(LIMIT), scratch).ok()??;
    out.status.success().then(|| parse(&out.stdout))?
}

fn parse(out: &[u8]) -> Option<Vec<Plugin>> {
    let v: Value = serde_json::from_slice(out).ok()?;
    Some(
        v.as_array()?
            .iter()
            .filter_map(|p| {
                Some(Plugin {
                    name: p["id"].as_str()?.split('@').next()?.to_string(),
                    version: p["version"].as_str().unwrap_or("").to_string(),
                    enabled: p["enabled"] != false,
                    path: PathBuf::from(p["installPath"].as_str()?),
                })
            })
            .collect(),
    )
}

/// The newest plugin folder whose `plugin.json` says it is `plugin` and
/// that has the skill: those synced from claude.ai, then installed ones.
/// One that is `off` is left out.
fn by_name(base: &Path, plugin: &str, skill: &str, off: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let below = |dirs: Vec<PathBuf>| -> Vec<PathBuf> {
        dirs.iter()
            .flat_map(|d| super::subdirs(d).into_iter().map(|n| d.join(n)))
            .collect()
    };
    let synced = below(below(vec![base.join("plugins").join("synced")]));
    let cache = below(below(below(vec![base.join("plugins").join("cache")])));
    [synced, cache].into_iter().find_map(|dirs| {
        dirs.into_iter()
            .filter(|d| !off(d))
            .filter_map(|d| {
                let text = std::fs::read_to_string(d.join(".claude-plugin/plugin.json")).ok()?;
                let v: Value = serde_json::from_str(&text).ok()?;
                (v["name"] == plugin).then_some(())?;
                Some((
                    version(v["version"].as_str().unwrap_or("")),
                    skill_in(&d, skill)?,
                ))
            })
            .max()
            .map(|(_, p)| p)
    })
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn skill_in(plugin: &Path, skill: &str) -> Option<PathBuf> {
    let p = plugin.join("skills").join(skill);
    p.join("SKILL.md").is_file().then_some(p)
}

/// A version's numbers, to compare (`1.10.0` is newer than `1.9.2`).
fn version(v: &str) -> Vec<u64> {
    v.split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{plugin, scratch, skill};
    use super::*;

    #[test]
    fn a_plugin_is_found_by_its_own_name_whatever_its_folder_is_called() {
        let base = scratch("byname");
        let at = base.join("plugins/synced/b1");
        // An update left the old folder without its files.
        std::fs::create_dir_all(at.join("demo")).unwrap();
        plugin(&at.join("demo~g2"), "demo", "1.9.0");
        skill(&at.join("demo~g2/skills/lint"), "Lint.");
        plugin(&at.join("demo~g3"), "demo", "1.10.0");
        skill(&at.join("demo~g3/skills/lint"), "Lint.");
        plugin(&at.join("lint"), "other", "9.0.0");
        skill(&at.join("lint/skills/lint"), "Not this one.");
        let hit = by_name(&base, "demo", "lint", &|_| false).unwrap();
        assert!(hit.starts_with(at.join("demo~g3")), "{hit:?}");
        assert_eq!(by_name(&base, "lint", "lint", &|_| false), None);
        assert_eq!(by_name(&base, "demo", "gone", &|_| false), None);
        // The listing says that one is turned off.
        let off = |d: &Path| same_dir(d, &at.join("demo~g3"));
        let hit = by_name(&base, "demo", "lint", &off).unwrap();
        assert!(hit.starts_with(at.join("demo~g2")), "{hit:?}");
    }

    #[test]
    fn the_newest_plugin_that_is_on_wins_and_one_turned_off_stays_off() {
        let base = scratch("listed");
        for d in ["old", "new", "off"] {
            skill(&base.join(d).join("skills/lint"), "Lint.");
        }
        let entry = |id: &str, v: &str, on: bool, dir: &str| {
            serde_json::json!({"id": id, "version": v, "enabled": on,
                "installPath": base.join(dir)})
        };
        let list = serde_json::json!([
            entry("demo@a", "1.9.0", true, "old"),
            entry("demo@b", "1.10.0", true, "new"),
            entry("demo@c", "2.0.0", false, "off"),
            entry("quiet@a", "1.0.0", false, "off"),
            entry("moved@a", "1.0.0", true, "nowhere"),
        ]);
        let l = parse(list.to_string().as_bytes()).unwrap();
        let Look::At(p) = look(&l, "demo", "lint") else {
            panic!("not found");
        };
        assert!(p.starts_with(base.join("new")), "{p:?}");
        assert!(matches!(look(&l, "quiet", "lint"), Look::Off));
        assert!(matches!(look(&l, "moved", "lint"), Look::Gone));
        assert!(matches!(look(&l, "absent", "lint"), Look::Gone));
        assert_eq!(parse(b"error: unknown command"), None);
    }

    /// The listing Claude Code 2 prints on Windows, shortened. A built-in
    /// plugin has no folder, and must not make the rest unreadable.
    #[test]
    fn a_windows_listing_with_built_in_plugins_is_read() {
        let l = parse(
            br#"[
              {"id": "demo@synced", "version": "1.2.1", "scope": "synced", "enabled": true,
               "installPath": "C:\\Users\\me\\.claude\\plugins\\synced\\a_b\\demo~g2"},
              {"id": "quiet@synced", "version": "0.2.2", "scope": "synced", "enabled": false,
               "installPath": "C:\\Users\\me\\.claude\\plugins\\synced\\a_b\\quiet~g2"},
              {"id": "tips@builtin", "version": "unknown", "scope": "user", "enabled": true,
               "displayName": "Tips", "defaultEnabled": true}
            ]"#,
        )
        .unwrap();
        let seen: Vec<_> = l.iter().map(|p| (p.name.as_str(), p.enabled)).collect();
        assert_eq!(seen, [("demo", true), ("quiet", false)]);
        assert!(l[0].path.to_string_lossy().ends_with("demo~g2"));
    }
}
