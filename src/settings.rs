//! Every key a project's config may set: its group on the settings page,
//! its kind (which values it takes), its shipped default, one line of help
//! and how a change applies. The config file, the dashboard and the code
//! that reads a number or a switch all take the key's default from here.

use crate::error::{AiqError, Result};
use std::collections::BTreeMap;

/// Which values a key takes. Each kind has its own check (`check`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// A whole number from `lo` to `hi`.
    Num(u64, u64),
    /// `on` or `off`.
    Switch,
    /// One of the words listed.
    Choice(&'static [&'static str]),
    /// One line of text.
    Text,
    /// A command line aiq runs (it must split into words).
    Command,
    /// A path in the repository (or an absolute one).
    Path,
    /// Comma-separated globs or paths.
    Paths,
    /// Local time windows (`peak_hours`).
    Window,
    /// `<plugin>:<skill>` names, comma-separated, or `none`.
    Skills,
    /// `engine:model`, or an engine alone.
    Tier,
    /// Address ranges, comma-separated.
    Cidrs,
    /// The weeks before aiq (`series YYYY-MM-DD value; ...`).
    Baseline,
    /// A branch name, or a pattern holding `{id}` for `task_branch`.
    Branch,
}

/// Who may change a key on the dashboard, and when it applies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit {
    /// Applies to the next job or tick; may be set for a limited time.
    Live,
    /// A command or path that picks a program or a file given to workers:
    /// only from this PC's own dashboard, never over the LAN.
    Local,
    /// Names branches, folders, sessions or locks that running work holds:
    /// only from this PC, never for a limited time, and refused while any
    /// job of the project runs.
    Identity,
    /// Read when `aiq serve` starts: only from this PC, never timed.
    Restart,
    /// Accepted in a config file for old files, used by nothing: not shown.
    Unused,
}

#[derive(Debug, Clone, Copy)]
pub struct Setting {
    pub key: &'static str,
    pub group: &'static str,
    pub kind: Kind,
    /// The shipped default; empty means unset (the feature is off, or
    /// aiq works it out, as the help says).
    pub default: &'static str,
    pub help: &'static str,
    pub edit: Edit,
}

const GATE: &str = "Merge queue and gate";
const WORK: &str = "Workers and engines";
const REVIEW: &str = "Review";
const PLAN: &str = "Planning and ideas";
const LIMITS: &str = "Limits, timeouts and budgets";
const ALARMS: &str = "Stalls and alarms";
const TRIALS: &str = "Trials and measures";
const PCS: &str = "Several PCs and the dashboard";
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "engine"];

const fn s(
    key: &'static str,
    group: &'static str,
    kind: Kind,
    default: &'static str,
    edit: Edit,
    help: &'static str,
) -> Setting {
    Setting {
        key,
        group,
        kind,
        default,
        help,
        edit,
    }
}

use Edit::{Identity, Live, Local, Restart, Unused};
use Kind::{
    Baseline, Branch, Choice, Cidrs, Command, Num, Path, Paths, Skills, Switch, Text, Tier, Window,
};

const MIN: Kind = Num(0, 10_080);
const POS_MIN: Kind = Num(1, 10_080);

/// Every key, in page order within its group.
#[rustfmt::skip]
pub const ALL: &[Setting] = &[
    s("main_branch", GATE, Branch, "main", Identity, "The branch aiq publishes to."),
    s("task_branch", GATE, Branch, "task/{id}", Identity, "The branch name of each issue's work; {id} is the issue."),
    s("worktrees", GATE, Text, "../{repo}.worktrees", Identity, "Where workers' worktrees live, relative to the repository; {repo} is its folder name."),
    s("ait", GATE, Command, "", Identity, "The ait command when `aiq project add --ait` gave none. Unset: AIT_EXE, else ait on PATH."),
    s("gate", GATE, Command, "", Local, "The command that must pass before a change lands."),
    s("gate_timeout_minutes", GATE, POS_MIN, "45", Live, "A gate running longer than this is stopped. With nothing named as failing it is gated once more, alone; a second time on the same commit counts as red."),
    s("gate_budget_minutes", GATE, MIN, "0", Live, "How long you want a gate to take: the Gate page draws it as a line over each run (0: off). It never fails a gate."),
    s("environment_words", GATE, Text, "", Live, "Comma-separated words that, in a red gate's failing step or first errors, mean the machine failed, not the change: not charged, gated again. Added to aiq's own list."),
    s("gate_hang_minutes", GATE, MIN, "10", Live, "A gate whose processes use no CPU this long is stopped and gated again (0: off). An agent PC uses its own value."),
    s("evidence_check", GATE, Command, "", Local, "Checks each issue's proof before its gate. Unset: none."),
    s("holdout", GATE, Command, "", Local, "Checks run after a green gate that workers never see. Unset: none."),
    s("gate_fingerprint", GATE, Command, "", Local, "Prints what the gate depends on outside the repository (a compiler's version, a database's schema). An earlier green is used again only while it prints the same. Unset: not asked."),
    s("recheck", GATE, Command, "", Local, "After rework of a red gate, runs only the failed tests first. Unset: off."),
    s("gate_rerun", GATE, Switch, "on", Live, "With recheck set: a red gate's failed tests (up to 20) are run again on the same tree before anyone is blamed."),
    s("gate_scope", GATE, Choice(&["full", "affected"]), "full", Live, "affected: a gate before merging runs only the tests the change can reach (GATE_SCOPE tells the gate script), and a full run on main follows. The gate script must support it."),
    s("gate_full_paths", GATE, Paths, "", Local, "With gate_scope affected: a change to one of these paths still gets every test. The protected paths always do."),
    s("full_run_landings", GATE, Num(1, 1_000), "10", Live, "With gate_scope affected: a full run on main is owed after this many commits land."),
    s("full_run_hours", GATE, Num(1, 168), "3", Live, "With gate_scope affected: a full run on main is owed this many hours after the first commit it has not seen."),
    s("auto_revert", GATE, Switch, "on", Live, "When main's full run is red and one landed issue clearly broke it (recheck finds it), its merge is taken back and the issue goes back to its builder."),
    s("batch_max", GATE, Num(1, 50), "5", Live, "How many reviewed changes one gate may test together."),
    s("refuse_blocked_same", GATE, Num(1, 100), "2", Live, "Red gates on the same test before an issue is blocked."),
    s("refuse_blocked_total", GATE, Num(1, 100), "3", Live, "Red gates in all before an issue is blocked."),
    s("gate_tries", GATE, Num(1, 100), "2", Live, "Red gates charged to an issue since you last answered before it waits for you; failed reviews do not count."),
    s("protected_paths", GATE, Paths, "", Local, "Changes to these paths wait for `aiq allow` (aiq's config and the gate script are always protected)."),
    s("protected_land_lines", GATE, Num(0, 100_000), "20", Live, "Waits on me recommends landing a protected change of at most this many lines."),
    s("canary_commit", GATE, Text, "", Local, "A commit or tag the gate must fail, run every canary_hours. Unset: no canary."),
    s("canary_hours", GATE, Num(1, 8_760), "24", Live, "How often the gate canary runs."),
    s("broken_test_window", GATE, Num(1, 1_000), "10", Live, "How many of the project's latest gate runs decide whether a test is broken."),
    s("broken_test_fails", GATE, Num(0, 1_000), "5", Live, "A test that failed at least this many of those runs, on two issues or more, is broken: a red of only broken tests is not charged and waits, and you are asked once to fix the test (0: off)."),
    s("flaky_bug_reds", GATE, Num(0, 1_000), "3", Live, "A known-flaky test that turned the gates of this many separate changes red in 7 days gets one P1 bug: the open one whose title names it is raised, else one is filed (0: off)."),
    s("flaky_main_gates", GATE, Num(0, 1_000), "10", Live, "A red test that passed on one of main's last this-many gates is gated once more before it is charged."),
    s("flaky_issues", GATE, Num(1, 100), "2", Live, "No longer used: confirmed flaky tests show on the Gate page. Kept so existing configs load."),
    s("flaky_notice_days", GATE, Num(0, 365), "3", Live, "No longer used: confirmed flaky tests show on the Gate page. Kept so existing configs load."),
    s("gate_resources", GATE, Text, "", Identity, "What the gate holds exclusively: two projects' gates naming one resource never run at once."),
    s("bug_prefix", GATE, Text, "BUG", Live, "Prefix of the P0 bug aiq files when main's own gate fails."),
    s("pregate", GATE, Command, "", Local, "A quick check (a build, the size and lint checks) of finished work before its review. Unset: none."),
    s("pregate_run", GATE, Switch, "on", Live, "aiq runs pregate itself on a finished build merged with main; off: the brief asks the builder to."),
    s("pregate_minutes", GATE, POS_MIN, "20", Live, "How long that check may wait and run; past it the build goes on to review."),
    s("burn_in", GATE, Num(0, 50), "5", Live, "With pregate and recheck set: times the tests in newly added files must pass before review (0: off)."),
    s("submit_key_check", GATE, Switch, "on", Live, "Without test_keys: a cited test no green gate passed and whose name the submitted tree never writes goes back at submit."),
    s("test_keys", GATE, Command, "", Local, "Prints test keys as the gate writes them. aiq runs it at submit and refuses a cited test not on its list. Unset: names are matched loosely."),
    s("workers", WORK, Num(0, 32), "2", Live, "Workers for this project's jobs."),
    s("worker_cores", WORK, Num(0, 1_024), "0", Live, "Cores each worker is told to use (AIQ_CORES, and {cores} in worker_env). 0: half this PC's logical cores shared by its worker slots, at least 1."),
    s("worker_env", WORK, Text, "", Local, "Variables workers get, as NAME=value words; {cores} is their core count, e.g. MY_TEST_THREADS={cores}. Unset: none."),
    s("worker_env_drop", WORK, Text, "", Local, "Variables of this PC that workers, gates and checks never see, e.g. SHOP_KEY, AWS_*. Unset: none."),
    s("lanes", WORK, Text, "", Identity, "Issue-prefix groups that never build at once in one lane, e.g. APP,WEB | DOC. Unset: one lane."),
    s("peak_hours", WORK, Window, "", Live, "Local time windows in which no worker starts, e.g. 14:00-20:00 Mon-Fri. Unset: none."),
    s("session_prefix", WORK, Text, "aiq-", Identity, "The ait session name prefix of aiq's workers."),
    s("tick_seconds", WORK, Num(1, 3_600), "60", Live, "Seconds between aiq run's ticks."),
    s("subagents", WORK, Switch, "off", Live, "On: workers keep the subagent tools."),
    s("resume_hours", WORK, Num(0, 720), "24", Live, "Rework resumes the builder's session if its last build ended within this many hours."),
    s("engine.claude", WORK, Command, "", Local, "The command that runs a worker. Dispatch is off until an engine is set."),
    s("resume.claude", WORK, Command, "", Local, "The command that resumes a worker's session."),
    s("clean.claude", WORK, Command, "", Local, "The clean-room engine command (aiq clean-room on)."),
    s("clean-resume.claude", WORK, Command, "", Local, "The clean-room resume command."),
    s("verify.claude", WORK, Command, "", Local, "The command for reviews. Unset: the engine command."),
    s("tier.light", WORK, Tier, "claude:haiku", Local, "Engine and model of the light tier."),
    s("tier.standard", WORK, Tier, "claude:sonnet", Local, "Engine and model of the standard tier."),
    s("tier.deep", WORK, Tier, "claude:opus", Local, "Engine and model of the deep tier."),
    s("effort.light", WORK, Choice(EFFORTS), "medium", Live, "Effort the light tier runs at. engine: leave it to the engine's own settings."),
    s("effort.standard", WORK, Choice(EFFORTS), "medium", Live, "Effort the standard tier runs at."),
    s("effort.deep", WORK, Choice(EFFORTS), "medium", Live, "Effort the deep tier runs at."),
    s("tools.build", WORK, Text, "", Local, "Words appended to a build's command in place of its own --tools."),
    s("tools.verify", WORK, Text, "", Local, "The same for reviews."),
    s("skills.build", WORK, Skills, "engineering:debug", Local, "The skills a build loads."),
    s("skills.verify", WORK, Skills, "engineering:code-review", Local, "The skills a review loads."),
    s("skills.frame", WORK, Skills, "engineering:testing-strategy", Local, "The skills a planning job loads."),
    s("skills.refine", WORK, Skills, "none", Local, "The skills a refine job loads."),
    s("skills.retro", WORK, Skills, "none", Local, "The skills a retro job loads."),
    s("skills.evidence", WORK, Skills, "none", Local, "The skills an evidence job loads."),
    s("prompt.build", WORK, Path, "", Local, "The build prompt file. Unset: aiq's own."),
    s("prompt.verify", WORK, Path, "", Local, "The review prompt file. Unset: aiq's own."),
    s("pack.build", WORK, Path, "", Local, "A folder copied into each build. Unset: none."),
    s("pack.verify", WORK, Path, "", Local, "A folder copied into each review. Unset: none."),
    s("review_comment_round", REVIEW, Switch, "on", Live, "A review refusal whose findings are all comments or docs gets one more automatic round, once per issue, even past review_rounds."),
    s("review_rounds", REVIEW, Num(1, 100), "2", Live, "Failed reviews of one issue before it waits for the owner (a repeat of an earlier finding waits sooner); triage never sends these back."),
    s("review_diff_lines", REVIEW, Num(0, 1_000_000), "800", Live, "Diff lines a review brief shows; files past it are listed and must be read."),
    s("review_skip", REVIEW, Paths, "", Live, "Files reviews neither show nor require, e.g. *.lock."),
    s("review_rules", REVIEW, Path, "", Local, "The project's rules file put into each review brief. Unset: none."),
    s("review_rules_lines", REVIEW, Num(0, 100_000), "200", Live, "Lines of the rules file a brief holds."),
    s("review_facts", REVIEW, Command, "", Local, "A command whose output gives reviewers facts; {base} and {tip} filled in. Unset: none."),
    s("review_facts_lines", REVIEW, Num(0, 100_000), "100", Live, "Lines of that output a brief holds."),
    s("review_facts_seconds", REVIEW, Num(1, 3_600), "120", Live, "How long that command may run."),
    s("review_lane_hold", REVIEW, Switch, "on", Live, "No new build while ait's review column is full."),
    s("goal", PLAN, Text, "", Live, "One line: what this project is for. Planners see it."),
    s("auto_promote", PLAN, Switch, "off", Live, "On: ideas agents file are built without your promotion."),
    s("ideas_per_day", PLAN, Num(0, 1_000), "10", Live, "Ideas agent sessions may file per 24 h."),
    s("tooling_label", PLAN, Text, "tooling", Live, "Issues with this label, or naming a protected path, wait for your go (aiq approve) before they are planned or built. Empty or off: off."),
    s("frame_jobs", PLAN, Switch, "off", Live, "On: planning jobs answer workers' questions."),
    s("frame_when_idle", PLAN, Switch, "on", Live, "A worker with nothing to build frames the next issue."),
    s("tier.frame", PLAN, Tier, "claude:sonnet", Local, "Engine and model of planning jobs."),
    s("effort.frame", PLAN, Choice(EFFORTS), "medium", Live, "Effort planning jobs run at."),
    s("retro_every", PLAN, Num(0, 10_000), "20", Live, "A retro after this many publishes (0: off)."),
    s("decisions", PLAN, Path, "", Local, "The owner's decisions file planners and triage read. Unset: none."),
    s("triage_jobs", PLAN, Switch, "off", Live, "On: a triage job takes a stop before it waits on you, and applies only what the decisions file or the stop allows."),
    s("triage_max", PLAN, Num(1, 20), "2", Live, "Triage jobs per issue in all, whatever their causes."),
    s("tier.triage", PLAN, Tier, "claude:opus", Local, "Engine and model of triage jobs; must differ from the model that built the issue."),
    s("effort.triage", PLAN, Choice(EFFORTS), "medium", Live, "Effort triage jobs run at."),
    s("timeout.build", LIMITS, POS_MIN, "150", Live, "Minutes a build may run."),
    s("timeout.verify", LIMITS, POS_MIN, "60", Live, "Minutes a review may run."),
    s("timeout.evidence", LIMITS, POS_MIN, "20", Live, "Minutes an evidence job may run."),
    s("timeout.frame", LIMITS, POS_MIN, "30", Live, "Minutes a planning job may run."),
    s("timeout.refine", LIMITS, POS_MIN, "20", Live, "Minutes a refine job may run."),
    s("timeout.retro", LIMITS, POS_MIN, "30", Live, "Minutes a retro may run."),
    s("timeout.triage", LIMITS, POS_MIN, "15", Live, "Minutes a triage job may run."),
    s("build_tokens_max", LIMITS, Num(0, 1_000_000_000), "15000000", Live, "Tokens a build session may read before it is stopped and carried on in a fresh one (0: no limit)."),
    s("stuck_tokens", LIMITS, Num(0, 1_000_000_000), "5000000", Live, "Tokens a build may read without changing a file. The first time it is told so in its own session; the second time it is stopped (0: off)."),
    s("budget.build", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per build (0: none); at 85% it pauses."),
    s("budget.verify", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per review (0: none)."),
    s("budget.evidence", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per evidence job (0: none)."),
    s("budget.frame", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per planning job (0: none)."),
    s("budget.refine", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per refine job (0: none)."),
    s("budget.retro", LIMITS, Num(0, 1_000_000_000), "0", Live, "Tokens per retro (0: none)."),
    s("budget.triage", LIMITS, Num(0, 1_000_000_000), "300000", Live, "Tokens per triage job (0: none)."),
    s("context_tokens", LIMITS, Num(1_000, 100_000_000), "1000000", Live, "The engine's context in tokens; context_tokens.<model> sets one model's (e.g. context_tokens.haiku = 200000). A brief that cannot fit is never sent."),
    s("context_margin_tokens", LIMITS, Num(0, 100_000_000), "150000", Live, "Context kept free of the brief: the engine's own start-up (system prompt, tools, skills) and room to work."),
    s("budget_pause_minutes", LIMITS, MIN, "60", Live, "How long a job over budget waits before it resumes."),
    s("boot_budget", LIMITS, Num(0, 10_000_000), "0", Live, "A build's start-up tokens over this raise a status item (0: none)."),
    s("prompt_prohibitions_max", LIMITS, Num(0, 100), "3", Live, "aiq lint-prompts fails a prompt with more prohibition lines."),
    s("stop_advice", LIMITS, Text, "", Live, "Advice given to a builder stopped twice (no progress, a repeated call, its ceiling) when aiq starts it once more in a fresh session instead of asking you. Unset: it waits on you."),
    s("stop_retries", LIMITS, Num(0, 5), "1", Live, "Fresh sessions with stop_advice an issue gets before a stop waits on you; an answer of yours starts the count again."),
    s("needs_you_max", LIMITS, Num(1, 100), "5", Live, "New builds pause at this many open items in Waits on me."),
    s("memory_hold", LIMITS, Num(0, 100), "85", Live, "New builds pause while this PC's memory in use stays at or above this percent (0: off)."),
    s("gate_memory_start", LIMITS, Num(0, 100), "75", Live, "A gate on this PC waits while memory in use stays at or above this percent, or free commit is under `gate_commit_floor_mb`, but only while aiq's own jobs run here; it starts anyway after 30 minutes, and new builds use this limit while a gate runs (0: off)."),
    s("gate_commit_floor_mb", LIMITS, Num(0, 1_048_576), "2048", Live, "Free commit (MB) under which memory counts as full on this PC, whatever the percentage: gates wait, builds hold and a red is the machine's (0: off). Gates also learn how much more they need from past gates here."),
    s("breaker_failures", LIMITS, Num(1, 1_000), "3", Live, "The breaker stops new builds after this many failed jobs in the window."),
    s("breaker_window", LIMITS, POS_MIN, "30", Live, "The breaker's window, minutes."),
    s("ceremony_max", LIMITS, Num(1, 1_000), "6", Live, "The breaker also stops builds above this many jobs per publish over 24 h."),
    s("ceremony_min_jobs", LIMITS, Num(1, 10_000), "12", Live, "Jobs in 24 h before the ceremony check applies."),
    s("stall_minutes", ALARMS, POS_MIN, "20", Live, "A worker silent this long is stopped."),
    s("stall_tool_minutes", ALARMS, POS_MIN, "90", Live, "The same while a tool call or background command it started still runs. An agent PC uses its own value."),
    s("stale_tick_minutes", ALARMS, POS_MIN, "5", Live, "aiq status warns when aiq run's last tick is older."),
    s("fault_retries", ALARMS, Num(1, 20), "2", Live, "Times aiq restarts an issue's worker lost to its own fault (or the machine's) before it parks the issue as an aiq fault."),
    s("publish_retries", ALARMS, Num(0, 20), "2", Live, "Times aiq tries again to publish a green gate whose publish failed before it parks the issue on Waits on me (0: park at once)."),
    s("aiq_error_pause_minutes", ALARMS, MIN, "30", Live, "Pause after a fresh session also failed on aiq's own engine error."),
    s("idle_alarm_minutes", ALARMS, MIN, "30", Live, "Ready work with free build slots and no build started this long is an item in Waits on me, with the reason (0: off)."),
    s("gate_wait_minutes", ALARMS, POS_MIN, "120", Live, "A review done this long and not integrated is a stall line."),
    s("baseline", TRIALS, Baseline, "", Live, "The weeks before aiq: series YYYY-MM-DD value; ..."),
    s("policy", TRIALS, Choice(&["default", "oldest", "smallest"]), "default", Live, "The dispatch order."),
    s("impact", TRIALS, Command, "", Local, "A command whose impact list goes into review briefs. Unset: none."),
    s("impact_trial", TRIALS, Switch, "off", Live, "Trial the impact list on half the reviews."),
    s("prohibition_trial", TRIALS, Switch, "off", Live, "Trial prompts without their prohibition lines."),
    s("lead_trial", TRIALS, Choice(&["off", "pilot", "on"]), "off", Live, "Split eligible builds at random: half may delegate to subagents. Off stops new enrolments; enrolled issues keep their arm."),
    s("lead_when", TRIALS, Text, "deep", Live, "Which builds the delegation trial enrols: deep, or label:<name>."),
    s("lead_max_delegations", TRIALS, Num(1, 20), "4", Live, "How many pieces a lead-arm build may hand to subagents."),
    s("prompt.lead", TRIALS, Path, "", Local, "The lead-arm brief section. Unset: aiq's own."),
    s("gate_machines", PCS, Choice(&["any", "agents", "host"]), "any", Live, "Where a gate runs when there are agent PCs."),
    s("agent_needs", PCS, Text, "", Local, "Programs an agent PC must have on PATH, comma-separated."),
    s("lan_allow", PCS, Cidrs, "", Restart, "Address ranges the LAN dashboard answers. Unset: private ranges. Applies when aiq serve starts."),
    s("tls_cert", PCS, Path, "", Restart, "The LAN dashboard's certificate. Unset: aiq's own. Applies when aiq serve starts."),
    s("tls_key", PCS, Path, "", Restart, "Its key. Applies when aiq serve starts."),
    s("burst_max", WORK, Num(0, 100), "", Unused, "Retired: delegations use workers."),
    s("allowed_tools", WORK, Text, "", Unused, "Not used."),
    s("denied_tools", WORK, Text, "", Unused, "Not used."),
    s("log_days", WORK, Num(0, 3_650), "", Unused, "Not used yet."),
];

/// Key families: any `<prefix><name>` is accepted, of the kind given
/// (lane-specific packs, other engines, more tiers).
pub const FAMILIES: &[(&str, Kind, Edit)] = &[
    ("engine.", Command, Local),
    ("resume.", Command, Local),
    ("clean.", Command, Local),
    ("clean-resume.", Command, Local),
    ("verify.", Command, Local),
    ("check.", Command, Local),
    ("pack.", Path, Local),
    ("prompt.", Path, Local),
    ("budget.", Num(0, 1_000_000_000), Live),
    ("context_tokens.", Num(1_000, 100_000_000), Live),
    ("tier.", Tier, Local),
    ("effort.", Choice(EFFORTS), Live),
    ("timeout.", POS_MIN, Live),
    ("tools.", Text, Local),
    ("skills.", Skills, Local),
];

/// The setting for `key`: its own entry, else one made from its family.
pub fn find(key: &str) -> Option<Setting> {
    if let Some(s) = ALL.iter().find(|s| s.key == key) {
        return Some(*s);
    }
    let (prefix, kind, edit) = FAMILIES
        .iter()
        .find(|(p, _, _)| key.len() > p.len() && key.starts_with(p))?;
    let _ = prefix;
    Some(Setting {
        key: "",
        group: "Other keys",
        kind: *kind,
        default: "",
        help: "Another key of this family; it works like the ones listed above.",
        edit: *edit,
    })
}

/// Keys aiq no longer reads, and what to set instead. A config that still
/// has one works on, with a warning.
const RETIRED: &[(&str, &str)] = &[(
    "first_build_ceiling",
    "every build now stops at build_tokens_max tokens (0: no limit)",
)];

/// What replaced `key`, when aiq no longer reads it.
pub fn retired(key: &str) -> Option<&'static str> {
    RETIRED.iter().find(|(k, _)| *k == key).map(|(_, now)| *now)
}

/// Whether a config file may set `key`.
pub fn known(key: &str) -> bool {
    find(key).is_some()
}

/// The shipped default of a number or switch key; an error names a key
/// the table lacks (a bug in aiq, caught by the unit tests).
pub fn default_of(key: &str) -> Result<&'static str> {
    ALL.iter()
        .find(|s| s.key == key)
        .map(|s| s.default)
        .ok_or_else(|| AiqError::config(format!("aiq has no default for '{key}'")))
}

/// How settings fit together, beyond each value's own shape: a value that
/// names another setting must name one that is set. Checked when the
/// dashboard saves a value and each time `aiq run` reads the config, so a
/// misfit is refused or raised once, not found by every job that starts.
/// `values` are the values in force (file and dashboard, not defaults).
pub fn fits(
    values: &BTreeMap<String, String>,
    key: &str,
    value: &str,
) -> std::result::Result<(), String> {
    if key.starts_with("worker_env") {
        return check(key, value);
    }
    if let Some(tier) = key.strip_prefix("tier.")
        && !value.is_empty()
    {
        // No engine at all is a valid state (dispatch is off).
        let mut engines: Vec<&str> = values
            .keys()
            .filter_map(|k| {
                k.strip_prefix("engine.")
                    .or_else(|| k.strip_prefix("clean."))
            })
            .collect();
        engines.sort_unstable();
        engines.dedup();
        let engine = value.split_once(':').map_or(value, |(e, _)| e);
        if let Some(first) = engines.first()
            && !engines.contains(&engine)
        {
            return Err(format!(
                "{key} = {value} names engine '{engine}', but engine.{engine} is not set \
                 (engines set: {}). A tier is engine:model, e.g. {first}:opus; its effort \
                 goes in effort.{tier}",
                engines.join(", ")
            ));
        }
    }
    Ok(())
}

/// Every value in force that does not fit the rest ([`fits`]).
pub fn misfits(values: &BTreeMap<String, String>) -> Vec<String> {
    values
        .iter()
        .filter_map(|(k, v)| fits(values, k, v).err())
        .collect()
}

/// Checks `v` (non-empty) as a value of `key`.
pub fn check(key: &str, v: &str) -> std::result::Result<(), String> {
    let set = find(key).ok_or_else(|| format!("'{key}' is not a setting aiq knows"))?;
    if v.contains('\n') || v.contains('\r') {
        return Err(format!("{key}: one line"));
    }
    match set.kind {
        Num(lo, hi) => match v.parse::<u64>() {
            Ok(n) if (lo..=hi).contains(&n) => Ok(()),
            _ => Err(format!("{key} takes a whole number from {lo} to {hi}")),
        },
        Switch if v == "on" || v == "off" => Ok(()),
        Switch => Err(format!("{key} is on or off")),
        Choice(words) if words.contains(&v) => Ok(()),
        Choice(words) => Err(format!("{key} is one of {}", words.join(", "))),
        Text if key == "worker_env" => crate::proc::cpu::pairs(v).map(|_| ()),
        Text if key == "worker_env_drop" => crate::proc::drops::check(v),
        Text => Ok(()),
        Command => match crate::proc::split(v) {
            Ok(w) if !w.is_empty() => Ok(()),
            Ok(_) => Err(format!("{key}: an empty command")),
            Err(e) => Err(format!("{key}: {}", e.message)),
        },
        Path if v.contains(',') => Err(format!("{key}: one path")),
        Path => Ok(()),
        Paths if v.split(',').all(|p| p.trim().is_empty()) => {
            Err(format!("{key} needs at least one path"))
        }
        Paths => Ok(()),
        Window => crate::peak::check(v),
        Skills => crate::skills::check(key, v).map_err(|e| e.message),
        Tier => {
            let ok = !v.contains(char::is_whitespace)
                && v.split(':').count() <= 2
                && v.split(':').all(|p| !p.is_empty());
            if ok {
                Ok(())
            } else {
                Err(format!("{key} is engine:model, e.g. claude:sonnet"))
            }
        }
        Cidrs => v
            .split(',')
            .try_for_each(|c| crate::lan::Cidr::parse(c).map(|_| ())),
        Baseline => crate::weekly::baseline(v).map(|_| ()),
        Branch => {
            let bad = v.starts_with('-') || v.contains(char::is_whitespace) || v.contains("..");
            if bad {
                Err(format!("{key} '{v}' is not a branch name"))
            } else if key == "task_branch" && !v.contains("{id}") {
                Err("task_branch must hold {id}".to_string())
            } else {
                Ok(())
            }
        }
    }
}

/// The kind's name for the page and the API.
pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Num(..) => "number",
        Switch => "switch",
        Choice(_) => "choice",
        Text => "text",
        Command => "command",
        Path => "path",
        Paths => "paths",
        Window => "window",
        Skills => "skills",
        Tier => "tier",
        Cidrs => "cidrs",
        Baseline => "baseline",
        Branch => "branch",
    }
}

pub fn edit_name(e: Edit) -> &'static str {
    match e {
        Live => "live",
        Local => "local",
        Identity => "identity",
        Restart => "restart",
        Unused => "unused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_once_and_every_default_checks() {
        for (i, s) in ALL.iter().enumerate() {
            assert!(!ALL[..i].iter().any(|o| o.key == s.key), "{} twice", s.key);
            assert!(!s.help.is_empty(), "{} has no help", s.key);
            if !s.default.is_empty() {
                assert_eq!(check(s.key, s.default), Ok(()), "{}", s.key);
            }
            if matches!(s.kind, Num(..) | Switch | Choice(_)) && s.edit != Unused {
                assert!(!s.default.is_empty(), "{} needs a default", s.key);
            }
        }
    }

    #[test]
    fn families_and_unknown_keys() {
        assert!(known("engine.codex"));
        assert!(known("pack.build.APP"));
        assert!(!known("engine."));
        assert!(!known("mian_branch"));
        assert_eq!(find("timeout.build").unwrap().default, "150");
    }

    #[test]
    fn kinds_refuse_bad_values() {
        assert!(check("review_diff_lines", "5000").is_ok());
        assert!(check("review_diff_lines", "abc").is_err());
        assert!(check("workers", "33").is_err());
        assert!(check("subagents", "yes").is_err());
        assert!(check("policy", "fastest").is_err());
        assert!(check("tier.deep", "claude opus").is_err());
        assert!(check("lan_allow", "10.0.0.0/8,192.168.1.0/24").is_ok());
        assert!(check("lan_allow", "nope").is_err());
        assert!(check("task_branch", "task/x").is_err());
        assert!(check("main_branch", "-x").is_err());
        assert!(check("gate", "sh \"unclosed").is_err());
        assert!(check("review_diff_lines", "1\n2").is_err());
    }

    #[test]
    fn a_tier_must_name_an_engine_that_is_set() {
        let v = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let set = v(&[("engine.claude", "claude -p")]);
        let e = fits(&set, "tier.deep", "opus:medium").unwrap_err();
        assert!(e.contains("engine.opus is not set"), "{e}");
        assert!(e.contains("effort.deep"), "{e}");
        assert!(fits(&set, "tier.deep", "claude:opus").is_ok());
        assert!(fits(&set, "tier.deep", "claude").is_ok());
        assert!(fits(&set, "tier.deep", "codex").is_err());
        // No engine set: dispatch is off, nothing to check against.
        assert!(fits(&v(&[]), "tier.deep", "opus:medium").is_ok());
        assert!(fits(&set, "workers", "opus").is_ok());
        let both = v(&[("engine.claude", "c"), ("tier.light", "gpt:mini")]);
        assert_eq!(misfits(&both).len(), 1);
    }
}
