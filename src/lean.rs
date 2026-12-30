//! Lean worker commands: what aiq adds to every claude worker command
//! before it runs, so a tenant does not have to trim it by hand.
//!
//! - **No MCP servers:** `--strict-mcp-config` is added unless the command
//!   already names `--strict-mcp-config` or `--mcp-config`. Without it a
//!   worker loads the account's connectors and plugin servers, which it
//!   cannot use, and pays for their definitions in every request.
//! - **A short tool list:** when neither the command nor `tools.<kind>`
//!   names `--tools`, aiq adds `--tools Read,Edit,Write,Bash,Grep,Glob`
//!   (plus `Agent` with `subagents = on`).
//! - **No subagents** (unless `subagents = on`): `Task`, `Agent` and
//!   `SendMessage` are taken out of the `--tools` list. A headless run ends
//!   when its main agent stops, so a subagent still working is cut off and
//!   its tokens are spent for nothing.
//!
//! - **Only the role's skills** (`crate::skills`): a job kind with no
//!   skills gets `--disable-slash-commands` and no `Skill` tool; one with
//!   skills gets the `Skill` tool, `--settings` and `--plugin-dir` from its
//!   pack, so it loads those skills and no other.
//!
//! Only commands whose program is `claude` (any folder, any extension) are
//! changed; other engines run exactly as written.

use crate::config::Config;
use crate::error::Result;
use std::path::Path;

/// The tools a worker gets when its command names none.
pub const DEFAULT_TOOLS: &str = "Read,Edit,Write,Bash,Grep,Glob";

/// The tools that start subagents.
const SUBAGENT_TOOLS: &[&str] = &["Task", "Agent", "SendMessage"];

/// `line` (a command as written, with `tools.<kind>` already appended) made
/// lean for a claude engine running a job of this kind.
pub fn apply(cfg: &Config, kind: &str, line: &str) -> String {
    let mut words = words(line);
    if !is_claude(words.first().map(String::as_str).unwrap_or("")) {
        return line.to_string();
    }
    if !words.iter().any(|w| {
        w == "--strict-mcp-config" || w == "--mcp-config" || w.starts_with("--mcp-config=")
    }) {
        words.push("--strict-mcp-config".into());
    }
    let on = subagents_on(cfg);
    // A command that sets its own skills keeps them; else the role decides.
    let own = sets_own_skills(&words);
    let skills = !own && !crate::skills::names(cfg, kind).is_empty();
    let no_skill_tool = !own && !skills;
    if !on || no_skill_tool {
        words = edit_tools(words, &|t| {
            (on || !SUBAGENT_TOOLS.contains(&t)) && !(no_skill_tool && t == "Skill")
        });
    }
    if !words
        .iter()
        .any(|w| w == "--tools" || w.starts_with("--tools="))
    {
        words.push("--tools".into());
        words.push(if on {
            format!("{DEFAULT_TOOLS},Agent")
        } else {
            DEFAULT_TOOLS.into()
        });
    }
    if skills {
        words = with_skills(words);
    } else if !own {
        words.push("--disable-slash-commands".into());
    }
    words.join(" ")
}

fn sets_own_skills(words: &[String]) -> bool {
    let own = [
        "--settings",
        "--plugin-dir",
        "--disable-slash-commands",
        "--bare",
    ];
    words.iter().any(|w| {
        own.iter()
            .any(|o| w == o || w.starts_with(&format!("{o}=")))
    })
}

/// The `Skill` tool added to the command's `--tools`, and the role's
/// settings and skills (written by `crate::skills::prepare`) loaded from
/// its pack.
fn with_skills(mut words: Vec<String>) -> Vec<String> {
    let lists: Vec<usize> = (0..words.len())
        .filter(|&i| {
            words[i].starts_with("--tools=")
                || (i > 0 && words[i - 1] == "--tools" && !words[i].starts_with('-'))
        })
        .collect();
    let has = |w: &str| {
        w.trim_start_matches("--tools=")
            .split(',')
            .any(|t| matches!(t.trim(), "Skill" | "default"))
    };
    if let Some(&first) = lists.first()
        && !lists.iter().any(|&i| has(&words[i]))
    {
        words[first].push_str(",Skill");
    }
    let dir = format!("{{pack}}/{}", crate::skills::FOLDER);
    words.extend([
        "--settings".to_string(),
        format!("{dir}/settings.json"),
        "--plugin-dir".to_string(),
        format!("{dir}/plugins"),
    ]);
    words
}

/// Whether `subagents = on` lets workers keep the subagent tools.
pub fn subagents_on(cfg: &Config) -> bool {
    matches!(
        cfg.get("subagents", "off")
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "on" | "true" | "yes"
    )
}

fn is_claude(prog: &str) -> bool {
    let name = prog
        .trim_matches('"')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    name == "claude" || name.starts_with("claude.")
}

/// The Claude Code this project's engine commands run, if any does.
pub fn claude_program(cfg: &Config) -> Option<String> {
    cfg.values
        .iter()
        .filter(|(k, _)| {
            k.split_once('.').is_some_and(|(k, _)| {
                matches!(k, "engine" | "resume" | "clean" | "clean-resume" | "verify")
            })
        })
        .filter_map(|(_, line)| words(line).into_iter().next())
        .find(|p| is_claude(p))
        .map(|p| p.trim_matches('"').to_string())
}

/// The words a job runs: `line` with its `{model}`, `{session}` and
/// `{pack}` filled in. When none of the skills it would load was found for
/// its pack, it starts as a job with none does.
pub fn fill(line: &str, model: &str, session: &str, pack: &Path) -> Result<Vec<String>> {
    let words = crate::proc::split(line)?
        .into_iter()
        .map(|w| {
            w.replace("{model}", model)
                .replace("{session}", session)
                .replace("{pack}", &pack.to_string_lossy())
        })
        .collect();
    let p = crate::skills::read(pack);
    if p.found.is_empty() && !p.missing.is_empty() {
        return Ok(without_skills(words, pack));
    }
    Ok(words)
}

/// `words` without what [`with_skills`] added.
fn without_skills(words: Vec<String>, pack: &Path) -> Vec<String> {
    let dir = format!("{}/{}", pack.to_string_lossy(), crate::skills::FOLDER);
    let mut out: Vec<String> = Vec::new();
    let mut removed = false;
    for w in words {
        if w == format!("{dir}/settings.json") || w == format!("{dir}/plugins") {
            out.pop();
            removed = true;
        } else {
            out.push(w);
        }
    }
    if removed {
        out = edit_tools(out, &|t| t != "Skill");
        out.push("--disable-slash-commands".into());
    }
    out
}

/// Every `--tools` list with only the tools `keep` keeps; a list left
/// empty is dropped with its option (the short list then takes its place).
fn edit_tools(words: Vec<String>, keep: &dyn Fn(&str) -> bool) -> Vec<String> {
    let keep = |list: &str| {
        list.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty() && keep(t))
            .collect::<Vec<_>>()
            .join(",")
    };
    let mut out: Vec<String> = Vec::new();
    let mut in_tools = false;
    for w in words {
        if let Some(list) = w.strip_prefix("--tools=") {
            let k = keep(list);
            if !k.is_empty() {
                out.push(format!("--tools={k}"));
            }
            in_tools = false;
            continue;
        }
        if w == "--tools" {
            in_tools = true;
            out.push(w);
            continue;
        }
        if in_tools && !w.starts_with('-') {
            let k = keep(&w);
            if !k.is_empty() {
                out.push(k);
            }
            continue;
        }
        in_tools = false;
        out.push(w);
    }
    // A `--tools` whose every name was taken out: drop the option.
    let mut fixed: Vec<String> = Vec::new();
    for (i, w) in out.iter().enumerate() {
        let next_is_option = out.get(i + 1).is_none_or(|n| n.starts_with('-'));
        if w == "--tools" && next_is_option {
            continue;
        }
        fixed.push(w.clone());
    }
    fixed
}

/// The words of a command as written (quotes kept), split on spaces
/// outside quotes.
pub(crate) fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in line.chars() {
        if c == '"' {
            quoted = !quoted;
        }
        if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(lines: &str) -> Config {
        Config::from_text(lines).unwrap()
    }

    // `retro` has no skills by default: its commands only gain
    // `--disable-slash-commands` for them.
    #[test]
    fn a_plain_claude_command_gets_no_mcp_and_the_short_tool_list() {
        let got = apply(
            &cfg(""),
            "retro",
            "claude -p --model {model} --session-id {session}",
        );
        assert_eq!(
            got,
            "claude -p --model {model} --session-id {session} --strict-mcp-config --tools Read,Edit,Write,Bash,Grep,Glob --disable-slash-commands"
        );
    }

    #[test]
    fn subagent_tools_are_taken_out_unless_subagents_is_on() {
        let line = "claude -p --strict-mcp-config --tools Bash,Read,Task,PowerShell,SendMessage,Agent --allowedTools Bash,Read";
        assert_eq!(
            apply(&cfg(""), "retro", line),
            "claude -p --strict-mcp-config --tools Bash,Read,PowerShell --allowedTools Bash,Read --disable-slash-commands"
        );
        assert_eq!(
            apply(&cfg("subagents = on\n"), "retro", line),
            format!("{line} --disable-slash-commands")
        );
        assert_eq!(
            apply(
                &cfg(""),
                "retro",
                "claude --tools=Task,Read --mcp-config m.json"
            ),
            "claude --tools=Read --mcp-config m.json --disable-slash-commands"
        );
    }

    #[test]
    fn a_tool_list_of_only_subagents_is_dropped_and_other_engines_are_untouched() {
        assert_eq!(
            apply(
                &cfg(""),
                "retro",
                "C:/bin/claude.exe -p --tools Task --verbose"
            ),
            "C:/bin/claude.exe -p --verbose --strict-mcp-config --tools Read,Edit,Write,Bash,Grep,Glob --disable-slash-commands"
        );
        let codex = "codex exec --model {model}";
        assert_eq!(apply(&cfg(""), "build", codex), codex);
    }

    #[test]
    fn a_role_with_skills_loads_only_them_and_one_without_loads_none() {
        let line = "claude -p --strict-mcp-config --tools Bash,Read,Skill";
        // The reviewer's default skill: the Skill tool, the settings that
        // hide every other skill, and its own skills from the pack.
        assert_eq!(
            apply(
                &cfg(""),
                "verify",
                "claude -p --strict-mcp-config --tools Bash,Read"
            ),
            "claude -p --strict-mcp-config --tools Bash,Read,Skill \
             --settings {pack}/.aiq-skills/settings.json --plugin-dir {pack}/.aiq-skills/plugins"
        );
        assert_eq!(
            apply(&cfg(""), "verify", line),
            format!(
                "{line} --settings {{pack}}/.aiq-skills/settings.json --plugin-dir {{pack}}/.aiq-skills/plugins"
            )
        );
        // `none`: the Skill tool goes and no skill loads.
        assert_eq!(
            apply(&cfg("skills.verify = none\n"), "verify", line),
            "claude -p --strict-mcp-config --tools Bash,Read --disable-slash-commands"
        );
        // A command that sets its own skills is left as it is.
        let own = "claude -p --strict-mcp-config --tools Read --settings my.json";
        assert_eq!(apply(&cfg(""), "build", own), own);
    }
}
