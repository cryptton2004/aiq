# aiq commands

Every command aiq has, what it does, and its options, grouped by what you do. Every command takes `--json`,
`--repo <path>` (default: the current folder) or `--project <name>` (a
registered project), and `--config <file>`.

aiq is one program for the whole PC, kept in one place (for example
`%LOCALAPPDATA%\Programs\aiq\aiq.exe`, on PATH), not a copy inside each
project. Each project is registered once with `aiq project add`, with the
ait it uses, and one `aiq run` serves them all; it can start from any
folder. Only the project's config, its gate script and its tracker live in
the project.

## Setting up

### Exit codes

The same as ait's:

| Code | Meaning |
|---|---|
| 0 | ok |
| 1 | error (git failed, i/o) |
| 2 | usage or config error |
| 3 | not found |
| 4 | refused |
| 5 | busy (another aiq is publishing; retry) |
| 6 | nothing to do |
| 7 | check failed |

Errors print `{"error":{"code","message","retryable","next"}}` on stdout with
`--json`, or one line on stderr ending in `NEXT: <command>` when there is one.
The JSON answers, error codes and HTTP API that programs may rely on are in
[API.md](API.md).

### What a worker may run

Everything aiq starts for a job, or runs from a project's config (engines,
the gate, checks), carries `AIQ_JOB_TOKEN`. With it set, aiq runs only what
reads: `status`, `log`, `stats`, `lint-prompts`, `trial`, `replay`, and
`price`, `workers`, `machines`, `project list` and `marker list` without a
change. Every other command is refused (`REFUSED`, exit 4) and written down
as an event `owner-only` `refused`, so a job cannot allow, land or gate its
own work. `aiq worker <job>` runs only with that job's own token, once. A
job runs as you: this stops mistakes, not a hostile program.

### Config

`key = value` lines, `#` comments. Read from `--config`, else `AIQ_CONFIG`,
else `tools/aiq/default.cfg` in the repository's main worktree. A missing
default file means every default. Unknown keys are refused (exit 2).

`aiq run` reads the config again before every tick, so a change to the
file (or a setting changed on the dashboard) applies from the next tick,
with no restart; `tick_seconds` too. The keys that changed are logged as a
`config reloaded` event. If the file no longer reads (a typo, an unknown
key), the run keeps the values it read last and `aiq status` shows a
`config` item under `needs_you` (also on the dashboard's Needs you list)
until the file reads again; any dashboard value whose time has ended is
dropped from those last values too. Only `lan_allow`, `tls_cert` and
`tls_key` wait for a restart: the LAN dashboard reads them when
`aiq serve --lan` starts. `aiq serve` reads the config again for each
request.

Every key below can also be set on the dashboard (Project settings, All
settings), where it wins over the file. A value saved there may be set for
4 hours, 1 day, 3 days or 1 week: then the first tick after its time
removes it, logs one `setting` event saying what it went back to, and the
loaded config ignores it from that moment even while `aiq run` is
stopped. Over the LAN dashboard only limits and switches can be changed;
commands, paths, branch and folder names and the network settings change
only on this PC's own dashboard. `main_branch`, `task_branch`,
`worktrees`, `ait`, `session_prefix`, `lanes` and `gate_resources` are
never timed and are refused while any job of the project runs. A cached
gate result counts only under the gate, evidence check and holdout
commands it was earned under, so changing one of them gates again. On an
agent PC, `gate_hang_minutes` and `stall_tool_minutes` come from that PC's
own config.

| Key | Default |
|---|---|
| `main_branch` | `main` |
| `worktrees` | `../{repo}.worktrees` (relative to the main worktree; `{repo}` is its folder name) |
| `ait` | the ait command. First found: the project's registered ait (`aiq project add --ait`), this key, `AIT_EXE`, the ait aiq ships, `ait` on PATH. A relative program path here is from the project's main checkout (one in `AIT_EXE` is from the folder aiq started in), wherever aiq, a worker or the gate runs |
| `gate` | none: integration refuses until it is set |
| `gate_timeout_minutes` | `45`; a gate stopped at this limit with nothing named as failing is gated once more, alone, before it is charged |
| `gate_budget_minutes` | `0` (none); how long you want a gate to take: the Gate page draws it over each run. It never fails or stops a gate |
| `environment_words` | none; comma-separated words that, in a red gate's failing step or first errors, mean the machine failed, not the change (not charged, gated again). Added to aiq's own list |
| `gate_hang_minutes` | `10`; a gate (or holdout or evidence check) whose processes all use no CPU this long is stopped as hung (looked at every quarter of it, at most every 2 minutes; on Windows aiq reads the process tree itself, and a tree with a process it cannot read is never called still). A hung gate is gated again at once and charged to nobody; `0` turns the check off |
| `evidence_check` | none (skipped) |
| `check.<name>` | none; a check of the project's own (a script that fails when, say, a label is left in comments). A criterion cites it as `check:<name>` (names: letters, digits, `-`, `_`, at most 40). When the builder stops, aiq runs each cited check on the committed tip in a fresh checkout (`<worktrees>/check-<ID>`), with `AIQ_ISSUE`, `AIQ_TIP` and `AIQ_BASE` (where the branch left main) set, under `gate_timeout_minutes`: a failing one sends the work back before a review is spent; one that cannot run is recorded (event `check` `error`) and left to the reviewer, never charged. The review brief says which checks passed on the change it reads, under "Proved by the project's checks". The build and plan briefs list the checks |
| `task_branch` | `task/{id}` |
| `refuse_blocked_same` / `refuse_blocked_total` | `2` / `3` |
| `session_prefix` | `aiq-` (aiq writes to ait as `aiq-integrator`) |
| `tick_seconds` | `60` |
| `protected_paths` | `tools/aiq/*.cfg`; comma-separated globs (`*`, `**`, `?`; `dir/` = everything under it). aiq's config and every file in the repository that `gate`, `holdout`, `recheck`, `pregate`, `evidence_check` or a `check.<name>` names are always added: each word with a slash (an option's value after `=` too), relative or absolute, and a bare name that is a file in the repository's root. Folders are not, and links are not followed. Of a `check.<name>` only the first file it names (its script) and the others in that file's folder or below it are added; files elsewhere are what it looks at, and stay free to change. List here any other file a check depends on |
| `protected_land_lines` | `20`; Waits on me recommends "Land it" for a protected change only when it changes at most this many lines (added plus removed, a binary file counts as more) and leaves the referee alone |
| `stale_tick_minutes` | `5` |
| `gate_scope` / `gate_full_paths` | `full` / none; `affected`: a gate before merging runs only the tests the change can reach, and full runs on main follow (see "Affected-only gates"). A change to a `gate_full_paths` glob, or to a protected path, still gets every test |
| `full_run_landings` / `full_run_hours` | `10` / `3`; with `gate_scope = affected`: a full run on main is owed after this many commits, or this many hours after the first commit it has not seen |
| `auto_revert` | `on`; when main's full run is red and one landed issue clearly broke it, its merge is taken back off main (see "Auto-revert"). Needs `recheck` |
| `batch_max` | `5` (most issues in one gate; aiq never waits to fill one) |
| `canary_commit` | none (no canary); a commit or ref the gate must fail |
| `baseline` | none; the weeks before aiq for the Measures page: `<series> <YYYY-MM-DD> <value>` entries split by `;` (series `lead_h`, `tokens_m`, `money`, `first_pass`, `escape`, `owner`, `publishes`, `risk`; the date is any day of the week) |
| `canary_hours` | `24` (how often the canary runs) |
| `broken_test_window` | `10`; how many of the project's latest real gate runs decide whether a test is broken |
| `broken_test_fails` | `5`; a test that failed at least this many of them, on two runs that share no issue, is broken: a red of only broken tests is not charged and waits, and Waits on me asks once to fix it (`0` turns it off; above `broken_test_window` is a config error) |
| `flaky_main_gates` | `10`; a failing test counts as passing on main when one of main's last this many green gates passed it |
| `flaky_bug_reds` | `3` (a known-flaky test that turned the gates of this many separate changes red in 7 days gets one P1 bug: the open one whose title names it is raised, else one is filed; `0`: off) |
| `flaky_issues` / `flaky_notice_days` | no longer used (confirmed flaky tests show on the Gate page); still accepted so existing configs load |
| `lan_allow` | private ranges and loopback; comma-separated address ranges (`192.168.1.0/24`) that may reach `aiq serve --lan` |
| `tls_cert` / `tls_key` | `AIQ_HOME/tls/cert.pem` / `key.pem`; the certificate and key `aiq serve --lan` uses |
| `engine.<name>` | none: build dispatch is off until one is set |
| `resume.<name>` | none (a resume starts the engine afresh, same ait session) |
| `tier.light` / `tier.standard` / `tier.deep` | `claude:haiku` / `claude:sonnet` / `claude:opus` (`engine:model`). While any `engine.<name>` is set, a tier must name one of them: the dashboard refuses another, and one in the config file is a Needs-you item ("a setting does not fit the rest of the config") until fixed |
| `effort.<tier>` | `medium` for every tier (`light`, `standard`, `deep`, `frame`, `triage`, any `tier.<name>`); one of `low`, `medium`, `high`, `xhigh`, `max`, or `engine`. aiq sets it on every job so no worker takes the effort from its user's own settings: it fills `{effort}` in the command; for Claude Code it also sets `CLAUDE_CODE_EFFORT_LEVEL` (which wins over the flag); for `codex exec` it adds or replaces `-c model_reasoning_effort=<level>` (`max` is `xhigh` there). Any other engine without `{effort}` keeps its own setting, and `aiq status` says so. `engine` sets nothing. Each job records `effort` and how it was passed |
| `workers` | `2` (builds at once in this project) |
| `worker_cores` | `0`; the cores each worker is told to use, as `AIQ_CORES` and `{cores}` in `worker_env`. `0`: half the logical cores of the PC it runs on, shared by that PC's worker slots, at least 1. A hint: aiq stops no tool from using more. A gate, holdout or evidence check gets `AIQ_CORES` = every logical core |
| `worker_env` | none; variables workers get, as `NAME=value` words (double quotes around one with spaces), with `{cores}` filled in: `worker_env = DOTNET_PROCESSOR_COUNT={cores} MSBUILDDISABLENODEREUSE=1`. A name starting `AIQ_`, `AIT_` or `GATE_` is refused (in the file: one `config` alarm, and workers run without the whole line) |
| `worker_env_drop` | none; variables of the PC that engines, gates, holdouts and checks do not inherit (on an agent, of that PC): names separated by commas, `*` at the end for every name with that start: `worker_env_drop = SHOP_KEY, AWS_*`. Case never counts. One that `worker_env` sets is given all the same. A name that would take `PATH`, another variable programs need, or an `AIQ_`, `AIT_` or `GATE_` one is refused (in the file: one `config` alarm, and only the others are dropped) |
| `lanes` | none (one lane); `A,B \| C` gives one build at a time per group of prefixes |
| `timeout.build` | `150` minutes |
| `stall_minutes` | `20` (no new engine output that long stops it) |
| `stall_tool_minutes` | `90` (the same, while a tool call the engine started, or a command or subagent it left in the background, is still running, such as a long pre-gate check or test run; never shorter than `stall_minutes`) |
| `aiq_error_pause_minutes` | `30` (after a fresh session also failed on one of aiq's own engine errors, the wait before the next fresh try) |
| `fault_retries` | `2`; how many times aiq restarts an issue's build, review or planning worker lost to its own fault or the machine's (a vanished worker, an engine aiq could not start) before it parks the issue as an aiq fault |
| `review_lane_hold` | `on` (while ait's `wip.in_review` is full, no new build or rework starts and finished builds are held; `off` turns this off) |
| `needs_you_max` | `5` (owner items at which no new build starts) |
| `memory_hold` | `85`; while this PC's last two machine samples, both under 3 minutes old, show memory in use at or above this percent, or less free commit than `gate_commit_floor_mb`, no new build, rework or main-red fix starts (`--now` delegations still do; running jobs, reviews and gates carry on). While a gate runs on this PC, the lower of this and `gate_memory_start` applies. Missing or old samples hold nothing. `0` turns it off |
| `gate_memory_start` | `75`; a gate that would run on this PC (not one placed on an agent) waits while its last two fresh samples show memory in use at or above this percent, or less free commit than `gate_commit_floor_mb`, or less free commit than past gates here used (the median drop in free commit during the last 10 gates on this PC and a quarter more, at most the largest, plus `gate_commit_floor_mb`; while the newest gate was red and ran under that floor, no less than it used), but only while aiq's own jobs (of any project, not on an agent) run on this PC, since only they can free memory aiq controls: its issues show `waiting` (`memory in use is N% (gate_memory_start = 75); the gate waits for headroom while K of aiq's jobs run on this PC ...` or `N GB of commit free, and gates here have needed M GB ...`), nothing is charged, a batch stays whole, and a cached result still lands. With nothing of aiq's running it starts at once, and after 30 minutes of waiting it starts anyway; either start is an event `gate` `memory-start` saying why. The gate canary waits the same way. While a gate runs on this PC, is starting, waits for headroom, or the gate canary runs, no new build starts (`a gate is running on this PC ...` / `a gate on this PC waits for memory headroom ...`). Only gates with a sample at or just before their start, at least one during the run and no gap over 3 minutes, that overlapped no other gate here, size that need. A red from a single issue's local gate whose samples show a peak from the minute before it started to its end (memory in use 95% or more, or free commit under `gate_commit_floor_mb`) is the machine's, whatever the output says, unless its failure names a file the change touched or a failed test that has not passed on main: not charged, gated again later, once per tip (kept with the pending retry); a second such red on the same tip is charged. A red, batch or solo, whose failing lines name a Windows crash code (`-1073740791`/`0xC0000409`, `-1073741819`/`0xC0000005`, `-2147024882`/`0x8007000E`: a test process killed for lack of memory) while the samples show such a peak is the machine's too, even when the test has not passed on main (same once-per-tip rule). A batch's red at a peak is split as any red and spends no member's free retry. The wait covers the gate's test steps, which run inside it: a project's gate scripts need no wait of their own. A local gate gets `AIQ_GATE_WAITED_MS` (how long it waited) and `AIQ_GATE_NEED_MB` (the free commit past gates needed) in its environment, its run folder (beside `gate.log`, which is left as the gate wrote it) gets `memory-wait.txt`: `aiq waited N s for memory before this gate (free commit needed X MB, free at start Y MB)`, and its `gate` event keeps `waited_ms` and `memory_mb` (the free commit it used, when the samples tell). `aiq stats` (`gates`) and the Gate page show the last gates' waits and memory use, and each slow test's spread over its last five runs. `0` turns admission and the build wait off |
| `gate_commit_floor_mb` | `2048`; free commit (MB) under which this PC's memory counts as full, whatever the percentage says: gates wait (`gate_memory_start`), builds hold (`memory_hold`) and a single issue's red at such a reading is the machine's. Commit belongs to the PC, so set the same value in every project on it. `0` turns the floor off; the need learned from past gates still applies. Gates on an agent PC are not held by memory |
| `stop_advice` | none; the advice a builder stopped twice for the same cause (or 4 times in all) gets when aiq starts it once more in a fresh session instead of asking you (unset: that stop waits on you) |
| `stop_retries` | `1` (fresh sessions with `stop_advice` per issue before a stop waits on you; your answer on the issue starts the count again) |
| `goal` | none; one line put at the top of every brief |
| `prompt.build` | none; a file (in the repository) appended to every build brief |
| `prompt_prohibitions_max` | `3` (`aiq lint-prompts` fails a prompt with more prohibition lines) |
| `subagents` | `off`; while off, aiq takes `Task`, `Agent` and `SendMessage` out of every claude worker's `--tools`, so a worker does not start subagents that its exit would cut off. `on` keeps them |
| `skills.<kind>` | `build`: `engineering:debug`; `verify` (reviews and refutations): `engineering:code-review`; `frame`: `engineering:testing-strategy`; `refine`, `retro`, `evidence`: `none`. The Claude Code skills a claude worker of that kind loads, as `<plugin>:<skill>` (comma-separated) or `none`; see "Role skills". A name that is not `<plugin>:<skill>` or a plain skill name, or a kind not in that list, is refused (exit 2) |
| `tools.<kind>` | none; engine words appended to the command of every job of that kind (`build`, `verify` (reviews and refutations), `evidence`, `frame`, `refine`, `retro`), first run and resume alike, to give it fewer tools, e.g. `tools.verify = --tools Read,Write,Bash,Grep,Glob` (a job still needs the tools its brief asks for, such as writing its verdict file). When they name `--tools`, they replace the command's own `--tools` (a second `--tools` would add to the first) |
| `pack.build` / `pack.build.<PREFIX>` | none; a folder (in the repository) copied into each build job, its path put where a command says `{pack}` |
| `clean.<name>` / `clean-resume.<name>` | none; the commands used instead of `engine.` / `resume.` while the clean room is on |
| `stuck_tokens` | `5000000`; tokens a build may read without changing a file before it is told it is stuck, and stopped the second time (0: off) |
| `build_tokens_max` | `15000000`; tokens a build session may read before it is stopped and carried on in a fresh one (0: no limit). The older `first_build_ceiling` is no longer read: a config that still has it works, with a warning in `aiq status` |
| `budget.build` | `0` (none); tokens per build job, stopped and paused at 85% |
| `budget_pause_minutes` | `60` (how long a job paused at its budget waits) |
| `context_tokens` / `context_margin_tokens` | `1000000` / `150000`; the engine's context in tokens (`context_tokens.<model>` sets one model's, e.g. `context_tokens.haiku = 200000`) and the part of it kept free of the brief (the engine's own start-up and room to work). A job whose brief, counted at one token per two bytes, is over the difference is never started (an agent PC checks the brief as it writes it); its issue is parked as an aiq fault with the cause, not charged to the work and not tried again until you choose Try again. A job the engine refuses as too long is treated the same |
| `boot_budget` | `0` (none); a build's start-up tokens over it (fresh sessions only) raise a Needs-you item |
| `verify.<name>` | none (`engine.<name>` reviews) |
| `timeout.verify` / `budget.verify` | `60` minutes / `0` (none) |
| `review_diff_lines` | `800` (diff lines a review brief shows, whole files only; changed files that do not fit are listed, and the reviewer must read each) |
| `review_comment_round` | `on`; a failed review whose findings are all comments or docs gets one more automatic round, once per issue, even past `review_rounds` |
| `review_rounds` | `2`; failed reviews of one issue (since the owner last answered) before it waits for the owner. A fail that upholds an earlier round's finding waits sooner, at `refuse_blocked_same`; `refuse_blocked_total` still counts every refusal, and whichever is reached first blocks. Triage jobs never take a failed-review block: it stays with the owner |
| `review_skip` | none; comma-separated globs (as `protected_paths`) of changed files a review leaves out and need not read, such as lockfiles. Files `.gitattributes` marks `linguist-generated` are left out too |
| `review_rules` / `review_rules_lines` | none / `200`; a file in the repository with the project's rules for every change. Its text as the reviewed change has it goes into every review brief under "Project rules", at most that many lines (the brief says when it was cut), with a sixth check ("the change follows the project's rules above") and a `rules` finding kind. Unset, or no such file in the change: nothing is said |
| `review_facts` / `review_facts_lines` / `review_facts_seconds` | none / `100` / `120`; a command run in the review's checkout before each review (`{base}` and `{tip}` filled in, `AIQ_BASE` and `AIQ_TIP` set; it should only read). Its stdout goes into the brief under "Facts about this change", at most that many lines. If it fails, prints nothing or runs too long, the brief says the facts are missing and the review runs anyway |
| `prompt.verify` / `pack.verify[.<PREFIX>]` | none; as `prompt.build` / `pack.build`, for reviews |
| `holdout` | none; a command run after a green gate on the same tree (same contract as `gate`); red refuses like a red gate |
| `recheck` | none (off); a command that runs only the tests an issue's own red gate failed, on its rework, before the review (see "Recheck") |
| `gate_fingerprint` | none; a command that prints what the gate depends on outside the repository; an earlier green is used again only while it prints the same (see "A gate's result expires when the gate changes") |
| `gate_rerun` | `on`; with `recheck` set, a red gate's failed tests are run again on the same tree before anyone is blamed (see "Recheck") |
| `pregate` | none; a quick check (a build, the size and lint checks, say) of finished work before its review (see "Pre-queue check") |
| `pregate_run` / `pregate_minutes` / `burn_in` | `on` / `20` / `5`; aiq runs `pregate` itself, within that many minutes of waiting and running, and the tests in newly added files that many times (needs `recheck`; `0` off). `pregate_run = off`: the build brief asks the builder to run `pregate` on its branch, with main merged in, before it stops |
| `gate_tries` | `2`; red gates charged to one issue since the owner last answered before it waits for the owner, whatever failed. Failed reviews do not count |
| `submit_key_check` | `on`; without `test_keys`, a cited test that no green gate passed and whose name the submitted tree never writes (word for word, or all its words in one file) goes back to the builder at submit (`off`: only the land check) |
| `test_keys` | none; a command that prints, one per line, the names of the project's tests exactly as the gate's `passed-tests.txt` writes them. Builders cite `test:` keys as it prints them, and aiq runs it at submit: a key that is not a printed name (or a whole class of one) goes back to the builder at once, and after the gate names are matched exactly, never guessed. Without it the briefs say "as the gate's passed list names them" and show one line of the project's last green gate |
| `timeout.evidence` / `budget.evidence` / `prompt.evidence` / `pack.evidence` | `20` / `0` / none / none (evidence jobs) |
| `auto_promote` | `off`: an issue an agent filed and an agent made ready is not built |
| `ideas_per_day` | `10` (ideas agent sessions may file per project in 24 h; extra ones are dropped) |
| `tooling_label` | `tooling`; an issue with this label, or naming a protected path, is not planned or built until `aiq approve` (see "Tooling work waits for the owner"); `off` (or empty) turns this off |
| `frame_jobs` | `off`; `on` lets planning jobs answer workers' questions |
| `triage_jobs` | `off`; `on` sends the stops listed under "Triage jobs" to a triage worker before they wait on the owner |
| `triage_max` | `2`; triage jobs per issue in all, whatever their causes |
| `tier.triage` / `timeout.triage` / `budget.triage` / `pack.triage` | `claude:opus` / `15` / `300000` / none (triage jobs; the model must differ from the one that last built or reviewed the issue, else `tier.deep`'s or `tier.standard`'s is used) |
| `frame_when_idle` | `on`: a worker slot left free after every buildable issue has started plans the next issue `ait next --frame` offers; `off` turns it off |
| `tier.frame` / `timeout.frame` / `budget.frame` / `prompt.frame` / `pack.frame` | `claude:sonnet` / `30` / `0` / none / none (frame jobs) |
| `timeout.refine` / `budget.refine` / `prompt.refine` / `pack.refine` | `20` / `0` / none / none (refine jobs, light tier) |
| `retro_every` | `20` publishes (also weekly); `0` turns the retrospective off |
| `timeout.retro` / `budget.retro` / `prompt.retro` / `pack.retro` | `30` / `0` / none / none (retro jobs, standard tier) |
| `prohibition_trial` | `off`; `on` splits issues into two arms, with and without the prompt's marked prohibition block (`aiq prohibitions`) |
| `bug_prefix` | `BUG` (the prefix of the bug aiq files when main is red) |
| `peak_hours` | none; local windows `HH:MM-HH:MM [Mon-Fri]`, `;`-separated, in which no worker starts |
| `resume_hours` | `24` (rework resumes the builder's engine session if its last build ended this recently; later it starts a fresh one, with the refusal in the brief all the same) |
| `breaker_failures` / `breaker_window` | `3` / `30` minutes (failed jobs in the window that open the breaker; `0` turns this cause off) |
| `ceremony_max` / `ceremony_min_jobs` | `6` / `12` (more wasted jobs per publish than this over 24 h, once that many jobs ran, opens the breaker; `0` turns it off) |
| `idle_alarm_minutes` | `30` (ready work, a free build slot and no build started this long is a Waits on me item and a `needs_you` entry of kind `idle`, with the reason; `0` turns it off) |
| `gate_wait_minutes` | `120` (reviews done this long and still not integrated is a `STALLED: gate wait` line) |
| `publish_retries` | `2` (times aiq tries again to publish a green gate whose publish failed, before it parks the issue on Waits on me; `0` parks at once) |
| `gate_resources` | none; comma-separated names of what the gate holds exclusively (e.g. `localdb`): gates of different projects run at once unless they share a name |
| `impact` | none; a command run in the review worktree (`AIQ_ISSUE`, `AIQ_BASE`, `AIQ_TIP` set) whose output (60 lines at most) goes into the verify brief as `## Impact`; a trial (`aiq trial`) |
| `impact_trial` | `off`; `on` splits reviews into two arms by issue, with and without the impact list |
| `lead_trial` | `off`; `pilot` or `on` enrols eligible builds and splits them at random, per issue, into a `lead` arm whose builds may hand bounded work to subagents and a `control` arm whose builds may not. An issue's arm is kept at its first build and every later build of it inherits it; `off` stops new enrolments only. Needs `subagents = off` (a build is refused before its claim otherwise); only claude engine commands are offered the subagent tool (`Agent`, added to `--tools` and any `--allowedTools`) |
| `lead_when` | `deep`: which builds the delegation trial enrols: `deep` (the deep tier) or `label:<name>` (issues with that ait label) |
| `lead_max_delegations` | `4`: how many pieces a lead-arm build is told it may hand to subagents (counted per job; more is reported, not stopped) |
| `prompt.lead` | none; a file in the repository used as the lead-arm brief section (`{max}` is `lead_max_delegations`); unset: aiq's own text |
| `decisions` | none; a file in the repository (200 lines at most) put into every frame brief, so planners answer from the owner's decisions before raising a question |
| `gate_machines` | `any`: a gate runs on an idle agent while this PC's slots are busy with builds, else here; `agents`: on an idle agent whenever there is one; `host`: always here |
| `agent_needs` | none; comma-separated programs an agent must have on PATH, beyond the first word of the engine, gate, holdout and evidence commands (which are always checked) |
| `policy` | `default` (ait's order); `oldest` (created first) or `smallest` (by size, XS first): the order ready issues are built in; see `aiq replay` |

A command is one line: a program and its arguments, double quotes around an
argument with spaces; no shell runs it.

A few more keys (`log_days`, ...) are accepted but not used yet.
`default.cfg` in this repository lists every key with a comment.

### `AIQ_HOME`

Shared by every project on the machine: `AIQ_HOME` if set, else
`%LOCALAPPDATA%\aiq` (Windows), else `$XDG_DATA_HOME/aiq` or
`~/.local/share/aiq`. It holds `projects.cfg` (the registry), `aiq.db` (the
event log, jobs, the gate cache with each test name stored once, kv;
SQLite in WAL mode, numbered migrations), `run.lock` and `heartbeat`. `logs/run.log` holds one JSON
line for every tick of `aiq run` that did something or failed (the same
rows the console shows), so they are kept when `aiq run` runs with no
console (Task Scheduler). On Windows, whether each worker still runs is
read from one process list per tick (bounded at 15 s); a list that cannot
be read never counts a worker as gone. A half of a tick that took 10 s or more is
always written, with `ms` and `took_ms` (how long each step and each
program aiq waited on took), and `over_budget` naming each step that took
30 s or more; each sample keeps the slowest half as `tick_steps`. It rolls over at 5 MB to `run.1.log` and
`run.2.log`.

### `aiq install`

Checks the config and adds the gate worktree, `<worktrees>/gate`, detached at
main. The owner's checkout stays on main and is not touched. Running it again
changes nothing. Refuses (4) when that folder exists and is not a worktree.

It also prints the one PowerShell line that registers `aiq run` in Task
Scheduler (at log on, never a second instance, restarted on failure, no time
limit, normal priority). A task registered by an older aiq keeps Windows'
default, below normal: aiq then schedules a little slower on a busy PC, and
gates still run at normal. Run the line again with `-Force` to change it.

JSON: `{"gate_worktree", "created", "config", "config_keys", "main", "project",
"scheduled_task"}`.

### `aiq project add <path> [--name <n>] [--weight <w>] [--ait <program>|bundled|off]`, `aiq project list`

Registers a repository (its config must load) under a name (default: its
folder name). The same folder under two names is refused (4). `--project
<name>` then reaches it from anywhere, and `aiq run` and `aiq stats` with
no `--project` cover every registered project.

`--ait <program>` links the project to its ait on this PC: the path of
`ait.exe` (a relative path is from the folder you run the command in; it
is stored as an absolute path). It is refused (3) unless the file exists.
The linked ait wins over the config's `ait`, `AIT_EXE` and PATH, for aiq
itself, in a build worker's `AIQ_AIT` and as the gate's `AIT_EXE`. Because it lives in
`AIQ_HOME/projects.cfg` (as `<name>.ait = <path>`), not in the repository,
each PC can keep ait wherever it likes.

Adding a registered folder again changes it: a new `--weight` or `--ait`
replaces the old one, and what you leave out is kept. `--ait off` removes
the link, so the config's `ait` (or `AIT_EXE`, or the ait aiq ships, or
PATH) applies again.

The ait aiq ships: each aiq names one ait release (`aiq version --json`
answers it as `ait`, such as `v0.3.5`). A project with no ait of its own
(no `--ait`, no config `ait`, no `AIT_EXE`) uses that one instead of
`ait` on PATH: aiq fetches it from ait's public releases into
`<AIQ_HOME>\ait\<tag>\` the first time it is needed (checked against the
release's sha256; a failed download is tried again after an hour, and
meanwhile PATH applies), and a newer aiq brings a newer ait. Before that
ait first reads a project's tracker, aiq runs `ait backup` with the ait the
project used before (or with the new one, when there was none), with a
10-minute limit; if the backup fails the project stays on its old ait
(event `ait` `switch-refused`), else event `ait` `switched` with the
backup. `--ait bundled` pins a project to the ait aiq ships, over its
config's `ait` and `AIT_EXE`. A project whose own ait is older than the one
aiq ships is named in `aiq status` warnings and on Waits on me (`Old ait`),
with the command that moves it; nothing moves it by itself.


Both answer the ait each project uses and where it came from (`ait`,
`ait_from`: `registry`, `config`, `AIT_EXE`, `bundled` or `PATH`). `project list` reads
each project's default config for that, and says whether it is paused
(`paused`: the reason, or null).

### `aiq project remove <name>`, `aiq project pause <name> [--reason r]`, `aiq project resume <name>`

`project remove` takes a project out of `projects.cfg`. A running `aiq
run` stops serving it at its next tick, with no restart (a run whose only
project it was ends). It is refused (4) while a job of the project is
running: `NEXT: aiq pause --project <name>, wait for its jobs to end,
then aiq project remove <name>`. Its history in aiq.db, its config, its
tracker, its worktrees and its repository are left as they are; `aiq
project add` brings it back. An unknown name is 3. Answer `{"project",
"removed": true}`.

`project pause` stops the whole project at the running `aiq run`'s next
tick: no builds, reviews, gates or publishes, until `project resume`.
Jobs already running end on their own and are collected after the resume.
`aiq status` shows `paused` (`the whole project is paused (<reason>); ...`)
and the Bridge shows it paused. It differs from `aiq pause`, which stops
only new workers while integration goes on. Answer `{"project",
"project_paused": reason or null}`; each change is a `setting` event.

### `aiq version`, `aiq help`

`aiq version --json` answers `{"version", "schema", "api", "features"}`:
the release, the aiq.db schema (migrations applied), the JSON contract
version (`api`, see docs/API.md) and the optional abilities this build has
(`serve`, `dashboard-controls`, `workers`, `delegate`, `trials`, `replay`,
`fair-share`, `update`). A client uses an optional ability only when its
name is listed.

### `aiq update [--check] [--from <file>] [--rollback]`

Replaces the aiq that runs this command with another one, keeping the one
it replaces beside it as `aiq.previous.exe`.

**One aiq per PC.** `<AIQ_HOME>/installed` names the PC's aiq. The first
copy that runs `aiq run`, `aiq serve`, `aiq agent` or `aiq update` (not
`--check`) records itself there. Another copy is refused for those commands
(`REFUSED`, exit 4): the message names both files and their versions, and
`next` says to run the recorded one, or to make this copy the PC's aiq with
`"<recorded>" update --from "<this copy>"` and then delete this copy. A copy
inside a registered project's repository is always refused for them. When
the recorded file no longer exists, the next copy records itself. Other
commands (`status`, `tick`, `version`, ...) run from any copy.
The guarantee is per `AIQ_HOME`: the run and the dashboard that share it
end up on one version once the run's current tick and gates have ended.
Workers already running finish on the exe they started with.

- With no option: asks GitHub for the latest release, and when it is newer
  downloads its zip and the `.sha256` file published beside it, checks one
  against the other (a mismatch is refused and changes nothing), and
  unpacks it. With an older or equal release it says aiq is up to date.
- `--check`: only says which release is the latest and whether it is newer
  (`{"version", "api", "schema", "exe", "pid", "previous", "latest", "newer"}`).
- `--from <file>`: installs an `aiq.exe` or a release zip you have.
- `--rollback`: puts `aiq.previous.exe` back (the current one becomes the
  previous one). Refused when that aiq does not know aiq.db's schema.

Before anything is replaced, the new aiq is run (`version --json`): it must
answer, speak the same API version, and know aiq.db's schema; otherwise the
update is refused (`USAGE` for a file that is not aiq, `REFUSED` for the
others) and nothing changes. The swap renames the running exe, which
Windows allows. Workers already running finish on the exe they started
with. `aiq run` notices the update (`<AIQ_HOME>/restart`), ends its current
tick and starts again with the same options on the new exe, inside the same
process tree, so a scheduled task keeps seeing it. `aiq run` and `aiq serve`
also look at their own exe file every few seconds: when it was replaced by
a file that answers as aiq (an update from any copy, the dashboard's panel,
or a file copied by hand), the run restarts after its current tick and the
dashboard restarts on the same port. `aiq run` writes `<AIQ_HOME>/run.json`
(`version`, `exe`, `pid`, `started_ms`); `aiq status` shows `run.aiq`
(`this`, `run`, `installed`, `update_waiting`, `alarm`) and a line
`AIQ VERSION: ...` while an update waits for the run or the run is on
another version than this aiq. The Bridge's Machines tile shows the run's
version, or that alarm.
An `aiq run` or `aiq serve` that meets an aiq.db newer than it knows (a
newer aiq upgraded it) restarts on its own exe file when that file knows
the newer schema: the run after its current tick, the dashboard on the same
port. Restarting never reads aiq.db again. With nothing newer installed,
`aiq run` writes one line to `logs/run.log` and exits with `CONFIG` instead
of failing every pass; started again, it does the same at once. A worker
waiting on an agent's job ends without a verdict when aiq.db moves on under
it, so the job counts as lost to aiq, not against the issue.
A download that cannot be made answers `UNAVAILABLE` (exit 1, retryable).
While a gate runs in any project, nothing is swapped (an update or a
rollback answers `BUSY`, exit 5, retryable, and changes nothing): update
again once the gate has ended. A gate so never runs while aiq is replaced.

## Publishing to main

### The publish rule

- With main checked out in the owner's checkout, a publish is
  `git merge --ff-only` there, after checking that the checkout is still at
  the main aiq read. Staged, unstaged and untracked changes on paths the
  publish does not change are kept as they are.
- It is held when a local change sits on a path the publish changes (the same
  rule git applies), when a file on disk sits where the publish adds a tracked
  file or folder (git would overwrite an ignored file silently), or while a
  merge, rebase, cherry-pick, revert or bisect is paused in that checkout.
- An untracked or ignored file where the publish adds that same file, with
  exactly the same content, is not in the way (the owner copied it in by
  hand, as on the day a project switches to aiq): it is replaced by the
  same bytes.
- After the fast-forward, any file the publish brought that is not on disk
  is checked out again from main; one still missing is listed as `missing`
  on the published row, and `aiq status` warns about it.
- With no checkout on main, only the branch moves, by a compare-and-swap
  `git update-ref`.
- The queue lives in git as refs under `refs/aiq/queue/`. An entry is removed
  only after main has the commit, so a crash at any point loses nothing.
- One publish at a time per repository: an OS lock on
  `<git-common-dir>/aiq/publish.lock`, released when the process ends.

### `aiq land <rev>`

Queues a commit that is a fast-forward of main, then runs one tick. Answers
with that commit's state: `published`, `held` (with `paths`) or `behind`.
`queued` is false when it was already in the queue. A commit aiq had queued
after a gate becomes yours then: it lands even if the gate has changed.

- Already on main: exit 6.
- Not a fast-forward of main: exit 4, `NOT_FAST_FORWARD`.
- Not a commit: exit 3.

### `aiq status [--line]`

Reads only. First whether `aiq run` is ticking on this machine
(`run: {"minutes_ago", "stale"}`; stale after `stale_tick_minutes`, or when
it never ran), then held publishes, with the paths in the way; then main,
the owner's checkout (the worktree that has main checked out), the gate
worktree and the queue.

Warnings come first, as `WARNING: ...`: the gate runs a script outside the
repository (aiq cannot protect it from workers), or files main has are
missing from the owner's checkout (aiq reads its config and runs the gate
from there; while `tools/aiq/default.cfg` is missing, main's committed copy
applies). A standing canary alarm follows, as `NEEDS YOU: ...`. Then up to three
stall lines, `STALLED: ...`: an issue in review whose reviews have all
been done for over 2 h but integration has not taken it (a held one says
why it is held and what releases it); a review child
ready and unclaimed for over 30 min (not when its parent is blocked or back
in rework: then it waits for the parent), with the reason the last
scheduling tick left it, such as the error its start failed with or the
hold on reviews; nothing published for 24 h while
issues are ready (once anything was ever published). They are left out
when ait cannot be reached. With an engine set, `workers: N of M worker
slot(s) idle: <why>` says why slots sit idle. M is the slots the project
may use now (its `workers`, the machine-wide cap, fair share, agents'
slots); a slot is taken by every running job but gates. The reason is the
last scheduling tick's own (paused, peak hours, the plan usage limit, the
breaker, the owner's queue at `needs_you_max`, the machine's workers
busy, ...); without one, "N issue(s) ready; the last tick started none:
<its reasons>", "N issue(s) ready to build; the next tick starts them" or
"nothing ready to build". When that decision no longer applies (over 10
minutes old, another aiq version, the slots or the pause changed since)
it says so and that the next scheduling tick decides; the page never
works a hold out on its own. Ready work with a free
slot and no build started for `idle_alarm_minutes` (30) is a `NEEDS YOU`
line with that reason (`needs_you` entry of kind `idle`) and an item on
Waits on me. An issue in review whose green merge waits in the publish
queue says so on its stall line instead of "integration has not taken it", and
so does one held on a protected path (`held: protected path ...; it waits for
\`aiq allow <ID>\``). A
standing boot alarm that the current `boot_budget` covers is cleared, not
shown.

`--line` prints one line for a SessionStart hook: the most urgent line
(main red, paused, needs you, aiq run stopped, stalled, held, warning), else a
summary (`aiq <project>: main <sha> green, <n> queued, last tick <m> min
ago`). JSON: `{"line": ...}`.

JSON: `{"main": {"sha","subject"}, "checkout", "gate_worktree": {"path","present"},
"queue": [{"sha","subject","state", ...}], "needs_you": [{"kind","reason"}],
"stalled": [...], "idle": <text or null>, "warnings": [<text>],
"cleanup": [{"what", "issue", "why"}]}`. `cleanup` lists, for the last
24 hours, each worktree aiq kept because it had work in it (`what`
`worktree kept`, gone once the folder is removed), each branch git
refused to delete (`branch kept`) and each stale claim it gave up (`claim
released`), one text line each. `stacked` lists the issues that wait for one
they are built on (`issue`, `waits_for`, `reason`; as text `WAITS: ...`).
Queue states:

- `ready`: publishing now would fast-forward main.
- `held`: `paths` lists local changes in the owner's checkout on paths this
  publish changes, or `reason` names an operation in progress there (a merge,
  rebase, cherry-pick, revert or bisect).
- `behind`: waits for the held entry named in `behind` (main is linear).
- `stale`: not a fast-forward of main any more; the next tick drops it.

### `aiq allow <ID>`

The owner lets `task/<ID>`'s change to protected paths land; it lands on
the next tick. The allow approves the protected change itself (a
fingerprint of the lines landing it would change in the protected files,
line numbers left out), not the tip: a rerun, a rebase or a rework with the same
protected change needs no new allow, and a different protected change is
held again with `it changed since you allowed it`. Work main already has is
not counted, and an allow still covers what is left once main got a part of
what you allowed. JSON: `{"issue", "tip",
"paths", "print"}`.

### `aiq approve <ID>`

The owner's go for one issue, tooling or not: on its own it is enough for
the next tick to plan or build the issue, and its children, even when the
project's ait approvals file does not cover it (see "What aiq may build or
plan"). It is one `owner` `approved` event (a second approve records
nothing) and counts as the owner's promotion of agent work. It never
stands for `aiq allow`: the build's change to protected paths still waits
for that before its gate. Refused inside a worker.

The answer says what happens next: `APP-1-02 will be built when a worker
is free`, `... will be planned when a worker is free`, `... is approved;
it still waits for <what>` (an unfinished need, a claim someone holds, a
blocked or decision state, an open question, a `wait:` note, planning
switched off), or `... is approved; nothing to start: <why>` (already in
review, done or dropped; framed already, so its children carry the work;
a review, milestone or release). JSON: `{"issue", "approved": true,
"already", "matched", "then", "waits_for", "text"}` (`matched`: why aiq
counts it as tooling, or null; `then`: `build`, `plan`, `waits` or
`none`; `waits_for`: the reasons, empty for `build` and `plan`).

### What aiq may build or plan

ait offers only issues its approvals file covers (`ait next`, `ait next
--frame`). aiq starts from that offer and adds the issues that have the
owner's go in aiq (`aiq approve`, **Build it**, a delegation, or the go of
the issue's direct parent):

- **Building:** every `ready` issue that `ait next --explain --all` holds
  back only for approval (`NOT_APPROVED`, `FRAME_ONLY`, `EXCLUDED`,
  `EXPIRED`, `NOT_STARTED`, `NO_APPROVALS_FILE`) and nothing else, so its
  needs are done, nobody claims it and ait's WIP limits have room. aiq
  checks this itself because `ait claim` does not check needs.
- **Planning:** every unclaimed `idea` or `planned` issue ait does not
  offer for framing.
- **Order:** ait's offer first; an added issue comes after ait's issues of
  the same priority. The project's `policy` then applies as before.
- Every other check is unchanged: open questions, `wait:` notes, agent
  promotion, peak hours, memory and launch holds, lanes, WIP limits.
- Uncovered issues without the go stay held and are not listed, except
  tooling work, which is listed under **Tooling to approve** (agent ideas
  nobody promoted are left out). At most 100 uncovered issues are read
  per tick to tell tooling work apart.

Dispatch, planning, the idle alarm and the demand number all read this
one answer.

### `aiq gate-next <ID> [--off]`

The owner has one issue in review gated before the others, alone. Only the
order changes: reviews, proof, protected paths and the gate itself are the
same. A gate that runs now finishes first; the rest of a split batch waits.
The oldest mark goes first, and after two marked gates in a row one ordinary
batch goes. The mark survives a restart and ends when the issue lands, is
sent back or is dropped; `--off` ends it sooner. An issue not in review yet
is refused (`aiq delegate <ID> --now` has it built ahead of the rest), and a
worker cannot use this. The Gate page has the same as a button, **Gate
next** / **Ordinary turn**, in its table "In review".

### `aiq land-now <ID>`

The owner lands one reviewed issue at once, without its gate: for a hotfix or
a small tweak that cannot wait. Its reviews and evidence must be there as for
any landing. aiq merges it with main, runs `pregate` on exactly that merge
(when it is set; at most `pregate_minutes`), and publishes that merge or
nothing. A gate that runs meanwhile is not stopped, but starts over, since
main moved.

It is refused when the publish queue is not empty, when your uncommitted
changes are in the way, when main or the issue changes during the check,
while a broken change is being taken back, inside a worker, while the issue
is built on another that has not landed (`NEXT` names that one), and when the
change edits what checks the others (aiq's config, or a file that `gate`,
`holdout`, `recheck`, `pregate`, `evidence_check` or a `check.<name>` names). Its other protected
paths are allowed by this landing, once.

The issue gets the note `landed without gate by the owner`, and main's full
run is owed at once: it goes before every other gate, and nothing else is
published until it has passed. If the hotfix broke main, it comes back off
(see "Auto-revert"). The Gate page has it as **Land now** in the table "In
review" (click twice to confirm; only on this PC's own dashboard); the last
column says how it went.

`aiq land <commit>` stays the way to land a commit that has no issue. Such a
commit is recorded as landed without a gate (event `publish`
`without-gate`), and with `gate_scope = affected` main's full run is owed at
once too.

### `aiq unpark <ID>`

The owner lets aiq integrate again an issue it parked: its gate went green
but publishing failed more than `publish_retries` times, so aiq stopped
trying rather than loop. Its tries start over and the next tick prepares it
again. Not parked: exit 6. Answer: `{"issue", "parked": false}`. The
dashboard's Waits on me shows a parked issue as **Parked publish**, with
**Integrate it again**.

### `aiq regate <ID>`

The owner gates again an issue a red gate sent back, on the branch it
already has, with no rebuild: for a red that was not the change's fault
(the gate or a tool it calls was broken at the time). The issue goes back
to review (`ait state <ID> in_review`, written as session `owner`, with a
note saying why), and the next tick gates it again exactly as integration
always does. Refused (`REFUSED`, exit 4) unless the issue is `ready` or
`blocked`, its last refusal was a red gate, its branch is still at the
commit it submitted and every review is done; `BUSY` while someone works on
it again. Answer: `{"issue", "state": "in_review", "from", "tip"}`. A red
again counts like any other red gate. The dashboard's Waits on me offers it
as **Gate it again** on an issue blocked by red gates.

## Running the queue

### `aiq tick`

One pass, then exit:

1. The queue, oldest first. Each entry (`results`) is `published`, `done`
   (already on main), `dropped` (no longer a fast-forward), `held` or `behind`.
2. Integration (when the repository has an ait tracker): every issue in
   review, in ait's order (`issues`); up to `batch_max` of them share one
   gate (see Batches). Then each claim one of aiq's sessions still holds
   on a dropped (or done, or released) issue is given up, so `ait check
   --git` has no `CLAIM_ON_CLOSED` to report and a push is not refused for
   it: an `issues` row `released` per claim. aiq also gives up its claim at
   once when it drops a review that asks for changes, and when the owner
   drops an issue from the dashboard.
   A claim one of aiq's worker sessions still holds on an issue that waits
   for the owner (`blocked` or `decision`), while no job of aiq's runs as
   that session, is given up too: its worker is gone (a crash, a reboot or
   a stopped `aiq run`), and the claim would refuse the owner's answer
   (`NOT_CLAIMANT`). The issue stays where it is; only the claim goes. The
   first tick after a restart does this, and so does answering the issue
   on the dashboard. A claim of one of aiq's worker sessions whose lease
   ran out (`stale`, on any issue) while no job of aiq's runs as that
   session is given up as well, with a note on the issue naming the job
   that ended: a review whose job died is then reviewed again, and a build
   carries on from its branch (`released` row). Only the claim aiq saw is
   given up (by its generation): one renewed or taken over since is left.
   Then the worktrees nothing will come back for are removed. Only folders
   directly in the worktrees folder whose name aiq gives (`task-`,
   `frame-`, `verify-`, `evidence-`, `recheck-`, `triage-` and the issue)
   are looked at, never `gate`, and never one whose issue has a job that
   runs or waits to be collected, or a live claim (an `aiq start` session),
   or that ait does not know. A folder goes only when nothing in it would
   be lost: nothing staged or changed but line endings (Git for Windows'
   `autocrlf` makes files look modified) and nothing untracked. That way
   go a `frame-`, `verify-`, `evidence-`, `recheck-` or `triage-` worktree
   whose job ended without its collector removing it, and a `task-`
   worktree whose issue is done, dropped or released, back in `idea` or
   `planned`, or `blocked` or `decision` with nothing on its branch that
   main lacks. Which folders these are is read from the issues' states
   alone; a folder of an issue still in work costs no git or ait call. A
   done issue whose branch main has loses its folder with
   whatever the build left in it, as after a landing. A branch goes too
   when main has all its commits. A folder with work in it is kept, looked
   at again at most once an hour (at once when its issue's state changes),
   and said again only when the reason changes (a `cleanup kept` event, and a line in `aiq status`). Records
   of worktree folders that no longer exist are pruned. One tick's sweep
   works on folders for at most 20 seconds; the rest waits for the next.
3. Workers (when an `engine.<name>` is set; see Workers): finished build
   jobs are collected, then ready issues are started (`workers`).
4. The gate canary, when `canary_commit` is set and `canary_hours` have
   passed since its last run (`canary`).

Nothing in the queue, no issue in review, no worker running or started and
no canary run: exit 6 (the message says why no build started).

JSON: `{"main", "results": [...], "issues": [{"issue", "state", "reason", ...}],
"canary": {"state": "ok"|"alarm", "commit", "reason"}}`.
Issue states:

- `published`: merged, gated, on main, done in ait; its task worktree and
  branch are removed (`cleanup` lists anything kept, and why). aiq's own
  folder goes with what the build left in it; any other checkout of the
  branch (a builder's own folder) goes only when nothing in it would be
  lost (see 2), else it is kept and `aiq status` names it. A leftover
  worktree (see 2) removed on a later tick is a `cleaned` row, with
  `worktree`.
- `queued`: gated green; its merge waits in the publish queue (`held` says
  why, e.g. your edit on a path it changes) and is closed once it lands.
- `done`: its `Issue-ID` merge was already on main; aiq closed it in ait.
- `refused`: rework needed (`cause` `gate-red` or `conflict`). The issue goes
  `ready` with the reason (`to`), or `blocked` with ` wake: owner` on the
  second refusal for the same cause or the third in all. Same note text as
  today's scripts: `finish refused [<cause>]: ...`.
- `held`: the proof does not hold (criteria not checked or without evidence,
  a criterion that names no proof when none cites a test, a `commit:` key
  not on the branch, a `file:` key the branch does not add or edit, a
  `review:` proof changed after its review, the evidence check
  failed, a cited test did not pass in this gate or names more than one
  passed test), or the change touches a protected path. It stays in review with one `finish held: ...` note per
  distinct reason; not counted as a refusal. A second, different hold of the
  same issue blocks it (`refused`, `cause` `held-twice`, ` wake: owner`).
- `interrupted` (with `job`): a gate a crashed aiq left running; the next
  gate of that tree runs again.
- `waiting`: not integrable yet (open review, no review, a review closed by
  the submitter, the branch moved since it was submitted, ait's own
  blockers); nothing is written. A submission with no review of its own
  gets it now (`review added` event, reason `this submission had no review;
  aiq added one`).
- `error`: something failed for this issue only (`reason`, `next`).

### `aiq run [--interval <s>] [--ticks <n>]`

A tick of every registered project (or only the one named by `--repo`,
`--project` or `--config`; or the current repository when none is
registered) every `tick_seconds` (or `--interval`) until stopped, or
`--ticks` times. One `aiq run` per machine (an OS lock on
`<AIQ_HOME>/run.lock`; a second one exits 5). The heartbeat is written
every `tick_seconds` (at most every minute) by a thread that does nothing
slow, so it stays fresh while a tick, a gate or a sample takes long.
While it is stale, any other command in a registered project prints
`WARNING: aiq run ...` on stderr (`status`, `serve` and `tick` show it
their own way).
Prints each tick as it runs (`--json`: `{"tick", "project", "pass"}` lines).
On a terminal, a line's colour says what it means, and comes from the row's
state: red failed (such as `error`, `refused`, `conflict`, a canary alarm),
yellow waits for you (such as `blocked`, `parked`, or held by your own
uncommitted files), green is `published`, the rest is plain. The same holds for `aiq
tick`, `aiq land` and every error. Each line starts from a colour reset, so
a colour left behind by a program aiq started does not reach it.
`NO_COLOR=1` turns the colours off; `CLICOLOR_FORCE=1` also colours text sent
to a pipe or a file, but never a `--json` command. `run.log` never carries
colour codes.
In each project, integration (the publish queue, the gate, the canary) runs
on a thread of its own beside the scheduling ticks, so builders keep
starting, and finished jobs are collected, while a gate runs; a new
integration starts on the first tick after the last one ended. Each half
prints its own line when it ends: integration's with `main`, `results` and
`issues`; scheduling's with `issues` (claims and worktrees it swept) and
`workers`, only when it has rows. `aiq tick` runs the two in turn. After `aiq update` it ends the tick it is in and
runs again on the new exe with the same options; the process that first
started it waits for it, and a later update restarts it from that same
process, so updates never leave a chain of waiting runs. Each project ticks on its own thread, so a long gate
in one project does not hold up another; gates whose `gate_resources` share
a name wait for each other (a lock per name in `AIQ_HOME`), and projects
take turns to dispatch so the machine cap holds. A run over the registry
(not one named by `--repo`, `--project` or `--config`) also looks for
projects registered after it started, every `tick_seconds` (at most every
minute), and starts serving each one it finds, with a `run` `added` event in
that project; a project removed and registered again is served again, and
one that ended its `--ticks` is not started twice. A project whose folder or
config does not load yet is tried again later and named once on stderr.

### Integration

An issue in review is integrated when its authority holds, read from ait
each time: a `submitted <sha>` note from its claim generation; every review
done, by a session other than the submitter's; `task/<ID>` still at that
commit (or with only clean merges of main on top); no ait blocker. Then:

1. Its criteria must prove it: all checked, all with evidence; every
   `commit:<sha>` must be on the branch. When a criterion cites a test, the
   rest is as before. When none does (a document, a setting, something that
   already holds), every criterion must name a proof: `commit:<sha>`,
   `file:<path>` (the branch's own change adds or edits that file, counted
   from where it left main; a deleted file does not count; no spaces in
   the path), `check:<name>` (the project's check `check.<name>` passes on
   the committed tip; aiq runs it at submit) or `review:` (optionally
   `review:<words>`: the blind reviewer checks it). A `review:` proof that
   names `handoff` or `note <n>` shows the reviewer that text (up to 8,000
   characters, a cut is marked) as the builder's own claim, to check
   against the change; `handoff` is the last one before the submission, and
   one the issue does not have is refused at submit. A criterion may cite a
   check beside a test too. Such an issue always gets its review, even when labelled
   `risk-low`, and its review brief lists those criteria under "Proved by
   your review". If a `review:` or `file:` proof changes after the review
   read it, the issue is held until it is resubmitted for review.
   A test proves a criterion only when the gate runs it and it passes: a
   skipped, excluded or expected-to-fail test proves nothing. So an issue
   whose criterion only a failing test could prove ("a test reproduces the
   bug", "fails today", "expected to fail") is blocked for you before its
   first build (`cannot be proven as written: ...`), and a plan with such
   a child is not filed (`the plan cannot be proven: ...`). Restate it as
   the fixed behaviour. The build, evidence, planning and triage briefs all
   carry the same "What proof aiq accepts" section.
2. `git merge-tree` merges the tip with main (a conflict is a rework
   refusal; no gate is spent). `git commit-tree` makes `Merge <ID>: <title>`
   with main as first parent; the body is the proof (criteria with evidence,
   reviews with who closed them), the last paragraph `Issue-ID: <ID>`. The
   task branch is not changed.
3. The gate worktree is put on that commit (`checkout --detach --force`,
   `clean -ffd`; ignored build output is kept). `evidence_check`, if set
   (not for a gate of main itself, which has no evidence), then `gate` run there with `GATE_RESULTS_DIR` (a fresh folder; the gate
   writes `passed-tests.txt`, optionally `failed-tests.txt`,
   `test-times.txt` and `flaky-tests.txt`: one test key per line, tests
   that failed and passed on the gate's own retry, kept on the `gate`
   event as `gate_flaky` and listed on the Gate page, reporting only; and
   `environment.txt`, whose first line says the machine failed, not the
   change: such a red is class environment, not charged),
   `GATE_CITED_TESTS` (the cited tests, space-separated), `AIQ_ISSUE`,
   `AIQ_BASE`, `AIQ_TIP`, and `AIT_EXE` (the project's ait, from
   `--ait` or the config's `ait`, when it names one program file, so a gate
   step that calls ait asks the same ait, with its config, as aiq does,
   whatever `AIT_EXE` the shell that started `aiq run` had). Exit 0 is green. Logs and results are kept under
   `<git-common-dir>/aiq/runs/`.
   A red gate is read before it is charged. aiq takes the failing step and
   its first error lines from the gate's output (a line `FAIL <step> (...)`
   and the block `=== <step>: FAIL ...` after it, or the first line of
   `failed-steps.txt` in `GATE_RESULTS_DIR`; a block header alone also
   names the step), with the gate worktree's path taken out. An error line
   says `error` (not a zero count such as `0 errors`), `fail:`, a number of
   failed tests above zero, `grew:`, `violation` or `exception`; a line
   that reports success (`ok ...`, `... passed: ...`, `...: ok`) and names
   no failure never counts. When the step's block has no error line, the
   first line shown is its last line before the gate's step table (`Step
   ... Result ... Time`, or `GATE: ...`) that is not a success line: a
   check prints its verdict last. The refusal reads `gate red at <step>: <first error>
   (exit n); main is unchanged; the gate's log is <path>`. Then:
   - **the branch's** (a build or compile error, a size or lint check, a
     failing test): rework, `ready`, with that reason in the note and the
     builder's brief. Only the *same* failure again goes to
     `blocked ... wake: owner` (`refuse_blocked_same`): a red that fails a
     test an earlier red failed (aiq keeps every failing test of each
     charged red, not only the five its text names), or, when neither
     named a test, the same step and error, line numbers aside. The
     owner's reason then adds `the same failure again: <tests> failed
     again; commits gated: <shas>` and main's commits since the branch
     base, labelled as context. `refuse_blocked_total` counts only
     refusals since the owner last answered, sent it back or had it gated
     again;
   - **the machine's** (the step's output names LocalDB or SQL Server
     failing, a refused connection, a full disk, a file in use, or the
     runtime or the OS running out of memory: `System.OutOfMemoryException`,
     `GC heap initialization failed`, `0x8007000E`, `The paging file is too
     small`, `os error 1455`, `Insufficient system resources exist`, on a
     line of the failing step's own output that is not a test's assertion
     or expectation quoting it): not charged. Quota or rate-limit words in a gate's output are the change's
     (a test of a rate limiter prints them). The issue stays in review (row `waiting`, cause
     `gate-environment`) and is gated again after 15, 30, then every 60
     minutes; from the second such red in a row a `gate` item under
     `needs_you` asks the owner to fix the machine, and the next green gate
     clears it. A red on this PC whose failing step's only failures are
     timeouts (`Timeout expired`, `The wait operation timed out`, ...; no
     other exception, no assertion quoting one) while memory reached 95% or
     commit free fell under `gate_commit_floor_mb` during the gate is suspected the
     machine's too and handled the same way; a real slow query fails again
     with headroom and is then charged;
   - **a known flake** (every failing test failed before on a tree that
     later passed, and no failing line names a file the change touched):
     never charged. Gated again at once; the same flake again on the same
     tip waits 15, 30, then 60 minutes, and from the third in a row one
     `gate` item asks the owner to fix or quarantine that test;
   - neither a known flake nor a suspect (below) when a failing line of the
     step (a line that names an error, a failure or a violation, or, when
     none does, the step's verdict line) names a path the change touched
     (`git diff --name-only main..<merged tree>`), as a whole path, case-blind,
     a position such as `:42` or `(42,3)` after it allowed: that red is the
     branch's, charged at once with no extra gate. A test whose input is the
     whole tree (an allowlist or rules test) fails on the file the branch
     added; the test itself is healthy. Progress lines (`compiled x.cs`) do
     not count, nor does a bare file name;
   - **other issues' tracker state** (the failing step is the tracker check,
     its name contains `ait check`, and every issue id its errors name is
     outside the gated issues, such as `DONE_NOT_MERGED APP-102-56` for an
     issue closed by hand): not charged, and every gate waits
     (`gate-environment`; a batch is not split, main is not gated for it).
     One `gate` item on Waits on me names those issues. aiq runs `ait check
     --git` itself every 5 minutes; once it no longer names them, gating
     resumes. When aiq's own check does not name them (the gate's tracker
     check differs from aiq's), or a hold it lifted comes straight back,
     the gate is tried again after 15, 30, then 60 minutes instead, and the
     item stays until a gate passes (events `integrate` `tracker-broken` /
     `tracker-ok`);
   - **a repeat on the same change**: a red that would be a suspect or a
     memory-peak red (below) and fails exactly the set of tests an earlier
     real run failed on the same issue at the same commit (alone or in a
     batch; a red read again from the cache is not another run) is the
     branch's at once, with the reason `the same tests failed again on the
     same commit of <id> (<tests>)`. Only branch, suspect and peak reds are
     that evidence; a known flake keeps its own rule;
   - **a broken test** (every failing test failed at least
     `broken_test_fails` (5) of the project's last `broken_test_window` (10)
     real gate runs, this one included, on at least two runs that share no
     issue, and the failure names no file the change touched): the gate's,
     not the change's. Not charged, handled like the machine's
     (`gate-environment`, gated again after 15, 30, then 60 minutes), with no
     machine alarm, and an issue's pending flake retry is left as it was. Each
     broken test is one `Broken test` item on Waits on me (event `gate`
     `broken-test`), until fewer than `broken_test_fails` of the window
     failed it (event `gate` `broken-test-cleared`, checked after each green
     gate). Cached replays, runs with no issue and a holdout failure that
     names no test do not count. `broken_test_fails = 0` turns it off;
   - **a suspect test** (every failing test passed on one of main's last
     `flaky_main_gates` (10) green gates, and the change touches no file the test names, by the
     same rule as "no progress" below): gated once more at once, not
     charged, and its retry is gated alone; the same tests failing the same
     way again on the same tip is the branch's (a different red there gets
     one more retry). A known flake's red is retried the same way, but
     never charged (above). Only a
     retry that is a real run of the same issue, commit and tree, is green
     and passed each test that failed confirms a flake: the pair is an
     event (`flake` `confirmed`, with both gate jobs) and a row of the Gate
     page's **Confirmed flaky tests**. Nothing about flaky tests waits on
     the owner: one that turned `flaky_bug_reds` (3) gates red in 7 days, on
     as many separate changes, gets one bug the workers build like any
     other. An open, unclaimed bug whose title names the test is raised to
     P1 (a claimed one is left alone); if there is none, aiq files `Flaky test: <test>` (P1, ready, note `origin: aiq
     flaky-test`). There is no second one while it is open, or after you
     drop it; after it is done, only later reds count (event `flaky-bug`
     `filed` or `raised`). The `flaky` item under `needs_you` is gone (one older
     aiq raised is not shown). Branches whose reds repeat on their retry (a
     test that reads the whole tree, broken by each branch in its own way)
     are never recorded. The failure text is the red's first error lines,
     lower case, with every number that starts a word (a count, a time, a
     line and column) folded, so `Rule1.cs` and `CS1503` still tell two
     failures apart. A gate that prints no error line gives an empty text:
     two such reds of one test count as the same failure. A notice raised
     by aiq 0.8.3 or older (counted by test name alone) is no longer shown.

   - **a hung gate** (its processes used no CPU for `gate_hang_minutes`,
     10; aiq stopped it and wrote `aiq: the gate hung` at the end of its
     log): gated again at once, not charged; a second hang on the same tip
     waits 15, 30, then 60 minutes like the machine's, with a `gate` item
     for the owner, and is never charged;
   - **a gate that ran out of time** (stopped at `gate_timeout_minutes`
     with no failing step and no failing test named): gated once more at
     once, alone, not charged (row `waiting`, cause `gate-timeout`). The
     same merged commit running out of time again under the same limit is
     the branch's, charged with the reason `the gate ran out of time twice
     on the same commit: ...`. Any other red of the issue in between, or a
     new commit, makes the next timeout a first one again.

   The `gate red` event carries `step`, `errors` and `class` (`branch`,
   `environment`, `flake`, `others`, `suspect`, `hung`, `timeout`).
4. After green, everything is read again: the authority, the criteria, and
   each `test:` key must name a test in `passed-tests.txt`. A key may leave
   out the class or carry more of it than the gate wrote (`test:M`,
   `test:C.M` and `test:Ns.C.M` all name `C.M`), and any row of a
   parameterised test (`C.M(1,"a")`) counts as `C.M`. A key that names
   tests of two different classes is ambiguous: the issue is held, and the
   reason names them. If main moved meanwhile, it
   merges and gates again (three gates at most per tick); main going
   backwards refuses.
5. The merge goes through the publish queue (the publish rule), then
   `ait done <ID> --summary <proof>` and the cleanup. If any step after the
   publish stops, the next tick finds the `Issue-ID` merge on main and only
   closes and cleans up.

Every transition is appended to the `events` table of aiq.db. One
integration at a time per repository (`<git-common-dir>/aiq/gate.lock`).

After a green gate, every outcome of each member is written down once
(an unchanged outcome on later ticks writes nothing): `integrate waiting`
(with the reason), `publish queued` (with the queue's verdict), `integrate
error`, `integrate parked`, and `publish published` once its merge is on
main. Each landing names its merge and who published it (`by`: `gate`,
`tick` or `land`), including merges the owner lands with `aiq land`; a
crash between the move of main and the record is written by the next
tick. An error after a green gate counts as a try; past `publish_retries`
the issue is parked (see `aiq unpark`). A green member that two later
passes say nothing about is an error of its own, but only while main is
still the commit it was gated on and no later gate of it has run: a green
of a main that moved on, or one a newer gate replaced, is dropped
quietly, since it can never publish. A publish right after a
gate waits up to 10 seconds for the publish lock another publish holds.

### Batches

Every issue whose authority and proof hold before the gate joins the batch,
in ait's order, up to `batch_max`:

- Their merges are chained onto main, one proof merge per issue (each with
  its own `Issue-ID`), and the gate runs once on the last one, with every
  member's cited tests in `GATE_CITED_TESTS` and their ids in `AIQ_ISSUE`.
- A member that conflicts with main is a rework refusal. One that conflicts
  only with an earlier member waits for the next round, and nothing is
  written on it (`waiting`, the reason names the member). Members past
  `batch_max` wait for the next tick.
- Green: every member's authority and evidence are read again, then main
  moves onto the whole chain at once (all or nothing). If one member changed
  or its evidence does not hold, nothing is published; that member is held
  or waits, and the rest are gated again in the same pass, without it. Published rows carry
  `batch` (the members).
- Not green: the batch is split. The member the failure points at is gated
  alone on main first, else the oldest: green, it is published at once and
  the rest are batched again; red, it alone is refused, then the rest go on
  together. An issue is charged only for a red gate of itself alone, or for
  a failed test that a rerun repeats on it alone and that passes without it
  (next points). A
  batch tree already gated red is split from the cache without a gate, so a
  combination that failed is not gated again until a member or main changes.
- The failure points at a member when only that one changed a file it names,
  or, with `recheck` set, when the failed tests (of more than 20, one per class,
  at most 20) first fail again at that member's merge: aiq runs them on the batch's merges from the
  first on, for at most `gate_timeout_minutes`. This only picks the member. When no merge, the last
  one included, can run the tests, none is picked.
  Event `batch` `split` keeps the choice (`first`), and event `batch`
  `culprit` says whether the verdict on that member alone then blamed it
  (`right`).
- **Reruns instead of its own gate:** with `recheck` set, the same failed
  tests run on main with that member alone, then on main without it (main
  includes what it is built on). It goes back to its builder at once, with no
  gate of its own, when one test the batch's gate failed fails again with it
  and is listed in `passed-tests.txt` without it, both by its exact name
  (arguments included); the run without it must exit 0. The refusal says
  "fails in a rerun of the failed tests" and names the test, both commits and
  the batch's gate log, and the others are batched again. Main red for its
  own reasons still charges nobody.
  Anything less leaves it to a gate of that member alone: a run that did not
  end by itself, a machine fault or a memory peak, only known-flaky tests,
  main moved meanwhile, no `recheck`. Event `batch` `settled` says which
  (`proven`, `tests` or `reason`).
- Red only on known-flaky tests (after the gate's own rerun): no member is
  to blame, so the batch is not split at once; the same batch is gated
  once more, afresh (event `batch` `flake-regate`). A second flake-only red
  of the same batch tree splits as above. A tracker red on other issues
  never splits (it holds every gate, above).
- An issue whose own gate (of itself alone) went red and was charged is
  gated alone, in its turn, until a gate of it goes green (a cached green
  counts); the other members batch without it. So is a member whose own red
  could not be charged yet because main could not be asked, and one the
  failed tests pointed at, at that commit: a new submission joins a batch
  again. The rest of the pass goes on without it.
- Between two gates of a pass, commits waiting in the publish queue land
  first, so the next gate runs on the main it lands on, and every member is
  read again. A red of a commit that was replaced during its gate is
  dropped; the new one is gated.

### Stacked branches

A branch may be built on another issue's branch that has not landed. aiq
sees it by the commits: one another issue submitted, in the branch and not
on main, belongs to the issue that submitted it first. Work that was
squashed, rebased or cherry-picked from another issue is not recognised; it
counts as the branch's own, and is reviewed and gated with it.

- **Submit** is refused when the branch carries a commit its issue has since
  replaced, one of a dropped issue, or one its issue never submitted (its
  message has that `Issue-ID`, and that issue's own branch has it too). The
  message names the issue and the commit. Merging the replacement does not
  help while the replaced commit is still in the branch.
- **Review:** the reviewer reads the upper issue's own part, and the brief
  names what it is built on. Both reviews may run at the same time.
- **Landing:** an issue joins a batch only after everything it carries, or
  once that is on main. Until then it waits, uncharged: row `waiting`,
  `waits_for`, `waits for <ID>, which it builds on (<its state>)`. A chain
  longer than `batch_max` lands over several gates. When the upper would be
  gated alone, or is marked with `aiq gate-next`, the lower takes its turn.
  `aiq land-now` on it names the lower one.
- **Blame:** the pre-queue check and the protected paths of the upper issue
  are read against main with what it carries, so the lower's faults and
  protected files are not the upper's.
- **The lower goes back:** the upper waits and keeps its review. When the
  lower is submitted again on top of its old commit, nothing is needed. When
  it replaced that commit, or was dropped, the upper goes back to its
  builder (cause `stack`), which counts as no refusal.
- **You are asked** (Waits on me, kind `Stacked branches`) only when nothing
  aiq does can land it: two issues that carry each other's commits, or a
  lower one marked done whose commit is not on main.

### Affected-only gates

With `gate_scope = affected`, the gate of a change (or a batch) gets
`GATE_SCOPE=affected`: its script runs the tests that the diff from
`AIQ_BASE` can reach, every test in `GATE_CITED_TESTS`, and its other steps.
All other gates get `GATE_SCOPE=full` and must run everything. aiq picks no
tests: the script does. Turn it on only once the script reads `GATE_SCOPE`.

- **What counts as proof.** Every run is kept with its scope. An affected
  green lands its members and proves nothing more: whether main is green,
  whether a broken test is fixed and whether the gate's environment works
  again are answered by full runs only. A gate may write `"scope": "full"`
  or `"affected"` in `gate-result.json` (with `run` and `tree`); one that
  ran some tests when all were asked for proves nothing, and its issues
  wait with that reason.
- **The full run on main.** The newest commit of main with a full green run
  is `refs/aiq/verified`. The first full run is made before any affected
  gate. After `full_run_landings` commits or `full_run_hours` the next one
  is owed: it goes before every other gate, also with nothing in review, and
  nothing is published until it has passed (rows `held`, cause `full-run`).
  A full gate of a change that lands counts too. A verified main is not run
  again until it moves.
- **It is red:** machine trouble is tried again after 15 minutes, and a red
  on known-flaky tests only is run again, up to three times. Otherwise main
  is red (below): only its fix may land.
- `aiq status` and the Gate page say how many commits the last full run is
  behind and whether one is owed.

### Auto-revert

When main's full run is red, aiq looks for the one landed change that broke
it: it runs the failed tests (`recheck`) at commits since the last full run,
halving the range, until they pass on one commit and fail on the next. That
merge is taken back when all of this holds: aiq merged it, no change that
landed later was built on it, it comes off main cleanly, and the publish
queue is empty. Then, step by step:

1. Main without the change gets a full gate, holdout included.
2. Main moves onto exactly that commit (`Revert <ID>: it broke main`), under
   the publish lock. If your checkout has uncommitted work on a path it
   changes, it waits; your files are never touched.
3. The issue is reopened and sent back with the failed tests, as a red gate
   of its own (it counts for `gate_tries`). `task/<ID>` gets one commit on
   top of the revert that holds the whole change again, unless someone moved
   the branch or has it checked out; the refusal says which. Its later gates
   run every test.

Nothing else is gated or published meanwhile, and a crash at any step is
picked up by the next tick. Work not landed yet that was built on the change
waits until it lands again. When the cause is not clear, or main without the
change is red too, nothing is taken back and main is red as below; event
`main` `no-revert` or `revert-dropped` says why.

### Main red

When a gate of a single issue fails the same way as a recent gate of a
different issue (the same test, naming none of the files either branch
changed; or, with no failed test, the same failing step and error text
on the same main), aiq gates main's own tree afresh, never from the
cache. A red whose failing lines name a file its branch changed is that
branch's and is never compared.

A green gate speaks only for the tests on its passed list: a test it did not
run (a gate may skip what a change does not touch) is not known to pass on
main. So a main that fails only tests its green gate had left out is red, not
"the environment". A gate that lists no passed tests counts by its colour.

If main is red in a way its tree passed before, nothing in the code
changed, so the gate's environment is broken (a service the tests need is
down, a disk is full):

- the issue is not charged, and every issue waits in review (`waiting`,
  "the gate's environment is broken ...");
- Waits on me shows one gate alarm naming the failure;
- every integration pass while it lasts gates main again, afresh, at most
  every 15 minutes, doubling to an hour, and at once when main's tree has
  changed; the first green lifts the hold and gating resumes by itself;
- when such a try fails the same tests (at most 20) with no sign of machine
  trouble, main's code may be the cause: the open bug that names a failing
  test, or a new one as below, may then pass the hold, be gated, and land
  though main owes a full run; nothing else may. Each try decides this anew.

aiq gates main itself when a red looks like main's: a second issue fails the
same way, or a red would be charged while main's tree has no green gate of
its own though aiq has published before (someone pushed to main outside
aiq), or its green gate left out a test the red failed, which some gate has
passed and the branch does not touch. The second case costs nothing while
only aiq moves main. With `recheck` set, and when the gate's own rerun failed
the tests again, only those tests (at most 20) are run on main first: when
all pass there the red is the branch's, with no gate of main. Either way main takes the red only when it fails one of the same tests (or, with no
test named, at the same step with the same error). A main that is green,
red in another way, or red only on a known flaky test leaves the red with
its branch, and is not asked again for two hours, unless a later branch
fails what main failed then, or a test that main's gate left out and nobody
asked about. A green gate of main that lists its passed tests without one it
was asked for does not settle that test: with `recheck` set it is run alone
on main, and main is red when it fails. Without an answer the gate's colour
counts. When the machine fails during main's gate,
nobody is charged and main is gated again after 15 minutes; at the third
time in a row (the first, for a main that passed before) every gate waits,
with one item on Waits on me, until main can be gated. A repaired main is
checked the same way, so machine trouble never leaves it red. A failure of the branch's own beside main's is charged once main
is repaired and the branch is gated again.

If main is red and its tree never passed:

- the issue is not charged: it waits in review (`waiting`, "main is
  red (...)"), and so does every other issue;
- aiq files one ready P0 bug (`<bug_prefix>-...`, "Main is red: <tests>",
  note `origin: aiq main-red`), whose text asks for `test:<name>` as proof,
  or takes an open bug that names a failing test; the workers build it first, whatever its
  lane, and it is the only issue integration takes. Until it has a slot,
  the next free slot is kept for it: no review, evidence, planning,
  triage or retro job, rework or new build takes it (row `idle`, "main is
  red: the next free slot goes to its fix <ID>"); running jobs are not
  stopped;
- `aiq status` shows `main_red` (`MAIN RED` in text);
- no gate runs while main has not moved. Once it moves (the bug's fix, or
  your own commit), main is gated again (afresh when its kept green did not
  run the red tests); green clears it, and a bug aiq filed that is still
  open is dropped as moot. That gate also counts as a full run main owes.

A red that names no failed test but whose output says tests did not run
(`NotExecuted`, `not executed`, `were not run`) is the environment's: it is
gated again later, never charged.

### `aiq pause [--reason r]`, `aiq resume`

Stops (or restarts) new workers, builds and reviews, in this project.
Running jobs finish; integration goes on. `aiq status` shows `paused`.
`aiq resume` also closes the breaker, and tests at once an engine that
refused the account.
The `peak_hours` window does the same on a schedule (local time; a worker
whose time limit would run into the window does not start either). The idle
row says why (`paused: ...`, `peak hours (...)`).

## Workers

### `aiq workers [<n>|off]`

The machine-wide cap on worker processes (build, review, evidence, frame,
refine and retro jobs), over every project on this PC; kept in aiq.db.
Each project's own `workers` still applies, lowered by the cap less the
jobs running in other projects. When the cap binds, the idle row says
`the machine's <n> workers are busy`. `off` removes it. Setting it writes a
`setting` event (`machine workers = <n>`) in every registered project, so
it shows as a marker on their charts, and the Bridge lists it with the
settings changed outside the config file. Project settings shows the cap
next to `workers`, warns while `workers` is above it (raising `workers`
alone then starts nothing more), and can change it, from the LAN
dashboard too, like other limits.
`--now` delegations pass peak hours and a pause, never this cap.

The idle row names the limit that binds: the cap (`the machine's <n>
workers are busy`) when it alone leaves fewer slots than `workers`, fair
share when the slots it keeps do.

The dashboard shows the slots a project may use now (its `workers`, the
cap, fair share and agents' slots) everywhere it shows slots (Builders
tile, Builders page, Work), and says why slots are idle and why each
queued delegation waits in the last scheduling tick's own words. When that
decision no longer applies (over 10 minutes old, another aiq version, the
slots or the pause changed since) it says that the next scheduling tick
decides.

Under the cap, slots are shared fairly (design §12): a free slot is kept
for each other project that has ready work, runs nothing, and has had less
worker time over the last 24 h for its `weight` (`aiq project add --weight`).
The idle row then says `fair share: ... slot(s) kept for <project>`; the
Builders page shows each project's worker minutes per weight.

### How workers build

`aiq tick` (and so `aiq run`) builds ready issues with headless model
workers; nobody needs to be at the PC.

- **Start.** While fewer than `workers` jobs run: reviews first, then your
  delegations (see `aiq delegate`), then, while fewer than
  `needs_you_max` items wait on the owner (issues `blocked ... wake: owner`,
  a canary alarm; the start-up cost alarm and the possibly-flaky notice are
  shown but not counted), the next issue `ait next` offers (per lane, in order) is
  claimed as the session `<session_prefix>build-<ID>`, gets the worktree
  `<worktrees>/task-<ID>` on `task/<ID>` (from main; reused if it exists),
  and a job. aiq starts `aiq worker <job>` detached. The worker, not the
  tick, checks out the job's worktree (for every kind of job: builds,
  reviews, evidence, planning, triage, retrospectives) and writes a
  review's brief, which reads that checkout, so a slow checkout never holds
  the tick; a review's or other scratch worktree goes when its engine ends.
  A checkout the worker cannot make ends the job as lost to aiq
  (`prepare_error` in its data), never charged. The worker then runs the engine of
  the issue's tier (`tier.<agent>`, default standard) in that worktree with
  the brief on stdin and `AIT_SESSION`, `AIQ_ISSUE`, `AIQ_GEN`,
  `AIQ_ATTEMPT` set. The tick does not wait. Rows (`workers`): `started`,
  `building` (with `minutes`), `idle` (with why).
- **The brief** (written by aiq): the project's `goal`, the parent issue's
  outcome, the outcome, the criteria, how to finish (commit on the branch,
  check each criterion with `test:` evidence, a question goes in a note and
  the issue is released, a wait on another issue goes in a `wait:` note,
  and before finishing reread each place the outcome names and check that
  each criterion's evidence shows the requested behaviour), and
  `prompt.build` if set.
- **Waiting on another issue.** A worker that can finish only once another
  issue is done (a check that needs it on main) writes `ait note <ID>
  "wait: <OTHER-ID> <why>"` and stops. aiq gives its claim back, links
  `<ID> needs <OTHER-ID>` in ait (so `ait next` holds it back), and moves
  on (row `waiting`, event `build`/`waiting`). It is not blocked and never
  shows in Waits on me. Once `<OTHER-ID>` has landed on main, its next
  build resumes the builder's engine session (however long the wait took)
  with `<OTHER-ID> is done and landed on main: yes (<sha>) ... Merge main
  into your branch, then finish the rest.` A wait on an issue that was
  dropped or does not exist is blocked for the owner instead (`... wake:
  owner`).
- **Dependencies are checked before every start** (new builds, rework,
  delegations, `aiq approve`): an issue ait says needs another first
  (its `needs` links, as `ait next` applies them; rework and delegations
  do not come through `ait next`) waits (`needs <ID> (<state>) first
  (ait)`), and so does a parent with children that are not done, released
  or dropped (`waits for its children to be done first: <ID> (<state>)`;
  review children aiq files do not count). Nothing new is claimed (rework keeps
  its builder's claim while it waits).
- **Given back without a reason.** A builder that gives the issue back
  with no `question:`, `wait:` or `answer:` note and no new commit, right
  after another such give-back of the same issue, is not started again:
  the issue is blocked for the owner (`its builder gave it back twice in a
  row without a question, a wait or a commit ... wake: owner`, event
  `build`/`gave-back`). Only a worker that released the issue itself and
  exited cleanly counts; a lease that ran out or a stopped worker does not.
- **Landed on main** is git's answer, never ait's state alone: an issue has
  landed when ait says done or released and its merge is on main's
  first-parent line, or, with no such merge, its task branch is gone or
  contained in main. A done issue whose task branch is not on main has not
  landed (`landed on main: no (<ID> is done in ait, but its branch ... is
  not on main)`). Each issue aiq publishes gets one note `landed on main:
  yes (<sha>)`.
- **Wakes are checked every pass.** A blocked issue whose reason ends
  `wake: <OTHER-ID> done` (any words after the id) is moved to `ready` on
  the first scheduling pass after `<OTHER-ID>` has landed on main, with the
  reason and a note `woken: <OTHER-ID> is done and landed on main: yes
  (<sha>)` (row `woken`, event `wake`/`woken`). A wake on an issue that was
  dropped or does not exist is turned into `... wake: owner` (event
  `wake`/`owner`). `wake: owner` itself is never touched.
- **The watchdog** is the worker process itself: past `timeout.build`
  minutes, with no new engine output for `stall_minutes` (`stall_tool_minutes`
  while a tool call the engine started has not answered yet, or a command
  or subagent it left in the background still runs, such as a long pre-gate
  check; the reason then says `with a tool call still running` or `with
  background work still running`), or when the
  engine makes the same tool call (same name and input) and gets the same
  answer 3 times with no commit in the task folder in between, it stops
  the engine (no progress). A poll whose answer changes is not a loop; one
  that never ends is still caught by the stall, budget and time limits.
  Asking about a background command and getting the same answer 3 times is
  a loop too: a worker should wait for the command, not ask again.
  `stall_tool_minutes` limits the silence, not how long a background
  command runs, so a forgotten server costs its slot that long once the
  worker goes quiet. aiq knows of background work only from an engine that
  lists it (Claude Code does), and does not check that it ended when the
  engine exits by itself. It records the exit and the whole job's token usage (every
  stream-json `result` line, and the requests after the last one) in
  aiq.db.
- **A build stopped at its time limit.** If that run made commits of its
  own on the branch (not main's, not merges of main), it gets one more run
  of 30 minutes to finish (event `build` `continued`); a second time-limit
  stop after it blocks the issue for you (`build stopped at the time limit
  again after its 30-minute continuation: ...`). A run that made no commit
  blocks the issue for you at once, with what it was doing: `stopped at
  the time limit (N min) with no commits; it was: <tools, files, last
  error, last words> wake: owner`. Triage and `stop_advice` take neither.
- **Collect.** An engine that exited 0 with commits on the branch, every
  criterion checked with evidence, and a passing `evidence_check` (run in
  the task worktree) is submitted by aiq: the note `submitted <sha>`, state
  `in_review` (as the builder's session), and a review child. Row
  `submitted`. A worker that released the issue: `released`. The review
  is added with `--group auto` when ait lists the `group-auto` feature;
  with an older ait that refuses the review's id because the parent's id
  group is full (`GROUP_FULL`), the review goes to the prefix's newest
  group with room, or a new group. A collect that fails is an `error` event in the log,
  and no second build starts on that issue until its job is collected.
  Each submit step is done once: the `submitted <sha>` note is written
  only when the issue has no note for that sha yet, `in_review` only when
  it is not in review already, and a review child only when this
  submission has none, so a collect that failed half-way never repeats a note.
- **A full review lane holds builds.** While ait's `wip.in_review` is at
  its limit (`ait overview`), a finished build is held: row `held` with
  the reason, one `build`/`held` event, no note, no relaunch, and no
  worker slot taken. It is submitted on the first tick with room. No new
  build or rework starts meanwhile (row `idle`: `ait's review lane is
  full (8/8 in review): gates are the bottleneck; ...`); main red's fix
  still goes first. `review_lane_hold = off` turns this off. A lane full
  only of work no gate can move (merges in the publish queue, issues held
  for you at a protected path or for their evidence) is not gate pressure:
  new builds start, up to `workers` finished builds held for a place, and
  the tick says so in a row `note` (`... only of work no gate can move
  (N in the publish queue, M held ...)`). A ready issue with an open
  question is a row `skipped` with the question.
- **aiq's own engine errors.** An engine that exits non-zero before its
  first turn (no model request), or answers `No conversation found` for a
  session aiq told it to resume, failed on how aiq started it, not on the
  work. The job keeps `aiq_error` (why) in its data and ends
  `interrupted`; event `build`/`aiq-error`. It is never a stop, never
  blocks the issue, and never counts toward the breaker or the ceremony.
  The build goes on at once in a fresh session on the same branch (row
  `resumed`, reason `aiq could not resume or start your earlier session,
  so this is a fresh session on the same branch. Before that: <the reason
  the failed job had>`), whose brief carries that reason, the review's
  findings and the issue's notes. When the fresh session fails the same
  way, the job is `paused` for `aiq_error_pause_minutes` and then tries a
  fresh session again, until `fault_retries` (below). A resume is only
  ever asked for a session whose first turn aiq saw in the engine's log,
  on the same engine and model: any other build starts a new session.
- **A worker that vanished** (a crash, a reboot, an aiq update) is aiq's
  fault, not the work's. One look that does not find its process is not
  proof (the process list can fail to read and a pid can be reused): the job
  stays `building` and is looked at again on a later tick, at least half a
  minute later; a second miss makes it gone. If the job still holds the
  issue's claim, it is marked `aiq_error` (event `build`/`aiq-error`, or
  `verify`/`aiq-error` for a review), never charged a stop, never counted
  by the breaker, and started again (`resumed`, reason `the worker process
  is gone ...; not charged to the work`). A review starts afresh; a
  planning job that vanished applies nothing and the question is framed
  again (row `lost`). Evidence, refine and retro jobs get the same second
  look and mark.
- **One engine per checkout.** aiq records every command it runs in a
  checkout (an engine, a gate and its evidence, rerun and holdout, a
  pre-queue check, a recheck) in `<AIQ_HOME>/running/` until it has ended.
  When its aiq is gone and something of it still runs, nothing else starts
  in that checkout: aiq stops the leftover first, and only when it is
  certain which process it is. On Linux that is every process whose
  environment holds the job's token. On Windows it is the recorded process
  with the exact creation time it had, and what it started; a leftover
  whose own starter is gone too is seen (it still holds its log open) but
  not stopped. Until it ends the row stays `building` (a gate: `waiting`)
  with a `reason` that ends `nothing else starts there until it ends`,
  nothing is charged, and after 30 minutes Waits on me shows a `Leftover
  process` item. An engine on an agent PC is told to stop and waited for
  while its agent answers. An agent lost for 90 seconds is a fault like a
  vanished worker (`agent lost: ...`), and a result that arrived before
  aiq gave the task up counts.

  The rules a crash may never break: automatic publishing needs a green
  gate; one engine per checkout; a machine's fault adds no charge and
  removes none; publishing twice changes nothing.
- **Parked after `fault_retries`.** When one issue's jobs of one kind were
  lost to aiq's faults more than `fault_retries` times (counted since that
  kind last ended well there, or since the owner last pressed Try again),
  aiq stops retrying: the issue is `blocked` with a reason that starts
  `aiq fault: aiq lost its <kind> worker <n> times (<why>); not charged to
  the work`, row `parked`. It is not a question about the work: Waits on
  me lists it as an "aiq fault" with one button, Try again (action
  `retry`), which makes it ready again and restarts the count.
- **One job's error stays that job's.** An error while aiq reads one
  finished job (a build, review, evidence, planning, refine, retro or
  triage job) never ends the tick or holds up the other jobs: it is
  logged as an `error` event on that issue (`step`, `job`, `reason`,
  `code`, `retryable`), the row is `error`, and the other jobs are read
  and new ones start. A job is ended only once its outcome is written, so
  an error before that leaves it to be read again on the next tick. The
  second error that is not retryable on the same job, or any error once
  the job began writing its outcome (a second read would replay the part
  written), ends the job (an aiq fault, never charged to the work) and
  blocks its issue with `aiq fault:
  aiq could not finish its <kind> job <job> (<why>); not charged to the
  work`, row `parked`, event `<kind>`/`parked`: Waits on me lists it with
  Try again. Only the job's own work is parked: an issue that is done or
  dropped, or that another session holds, is left as it is and only the
  job ends (row and event `ended`); a live claim of the job's own guards
  the block by its generation. A park counts once ait shows the issue
  blocked; if ait refuses, the job stays open (event
  `<kind>`/`park-failed`) and the park is tried again next tick.
  Retryable errors (an ait that timed out) before any write are only
  logged. The tick's other steps run the same way: the claim and worktree
  sweeps and the token recount, each kind of job start and each issue it
  would start, every ready issue a build would start on, and the owner's
  delegations. One that fails is an `error` event and row (`kind` names
  the step, e.g. `stale-claims`, `review-start`, `build-start`), and the
  rest go on. An integration that fails is an `integration` error row and
  scheduling still runs. A delegated issue ait no longer has leaves the
  queue (row `gone`). Only aiq's own database, the dispatch lock or a
  handed-over host still end a tick.
- **Texts fitted to ait's limits.** ait refuses a title over 300
  characters, evidence or a criterion over 500 characters, a `--ran` text
  over 500 bytes and a body over 1,000,000 bytes. aiq fits every such text
  before it calls ait (each line of several criteria on its own).
  Evidence keeps every proof key (`test:...`, `commit:...`, a bare
  `review:`) whole and drops the prose around them first, marked `; aiq
  cut the rest (over ait's 500 characters)`. Keys are never cut: an
  evidence job whose keys alone are too long goes back to its builder
  (`an evidence job wrote more proof keys for criteria <n> than fit ait's
  500 characters`), and an integration re-point that would not fit is not
  written, nor one whose text would not read back as the passed tests; the
  issue is held instead (`criterion <n>: its re-pointed keys do not fit
  ait's 500 characters`, `... would not read back as the passed tests`). Anything else is cut at a word,
  ending in `…`. An evidence job's note still lists what the job wrote in
  full.
- **No progress after a refusal.** A rework whose changes (since the commit
  that was refused) touch none of the files the refusal named (or, after a
  red gate, none of the tests it named) is not submitted: it counts as a
  stop, with the reason `no progress: ...`. A test names a file when a part
  of its key (split at `.`, `:`, `/`, `\`, `#`) equals the file's name
  without its extension, or two or more of that name's dotted pieces
  written together, ignoring case, `_` and `-` (`AgentSelfTest.Case` names
  `Agent.SelfTest.Gate.ps1`). A named folder counts as touched by any
  change under it (by whole path parts: `tests/unit/a.rs` is under
  `tests`, `tests-old/a.rs` is not). A named test that the gate was given
  as cited (`GATE_CITED_TESTS`) and that no criterion cites any more counts
  as progress: the rework fixed the evidence, not the code. The rule is
  skipped when the owner ruled on the issue since the last submit (an
  `answer:` or `owner:` note the owner wrote, not one an aiq session
  wrote), and whenever anything the builder controls moved since the
  refusal: a new commit on the branch (whatever files it changed), a note
  of at least 20 characters from the builder's own session that is not
  one of aiq's lifecycle notes (`submitted`, `finish ...`, `origin:`,
  `wait:`, `question:`, `landed on main:`, `woken:`), so a fix that lives
  in notes counts, or an `answer:` note (anyone's) that says to resubmit
  unchanged (`resubmit`, `submit as is`, `unchanged`). The rework then goes
  on to review and the gate. Only a rework that did none of these is "no
  progress".
- **One clarification per refusal.** The first "no progress" after a
  refusal is not a stop: the builder is resumed, uncharged, with what the
  refusal named and how to say the fix is elsewhere (`... write \`ait note
  <ID> "rework: <why the fix is elsewhere>"\` ...`). aiq remembers which
  refusal had it, across restarts; a second "no progress" on the same
  refusal is a stop.
- **One resume.** Anything else (no commit, criteria not proven, stopped by
  the watchdog, a worker that died) resumes the same ait session, and the
  same engine session through `resume.<name>` if set, with the reason in
  the brief (`resumed`). A worker that vanished is not a stop (above). The
  second stop with the same cause sets the issue
  `blocked` with `build stopped twice: <why> wake: owner` (`blocked`), and
  so does the fourth stop of any cause (`build stopped 4 times: ...`),
  unless `stop_advice` is set: then that stop starts the build once
  more (`stop_retries`) in a fresh session whose brief gives the stop and
  the advice (`resumed`, one `build`/`advised` event), and only the stop
  after that waits on you. Your answer on the issue starts the count again.
- **Rework goes back to its builder.** An issue refused (red gate, conflict)
  or held after its build comes back to ready; its next build resumes the
  same engine session if the last build ended within `resume_hours`, with
  the refusal in the brief (`rework`). Past `resume_hours`, or when the
  first build was not aiq's, a fresh session starts, with the refusal in
  its brief too; it counts as rework. A
  refusal that later submitted work answered is left out. After a red gate with more than five failed tests the
  brief lists them all (up to 100). Resume or fresh is chosen by what a
  resume would cost: a session whose context had grown past 150,000 tokens
  (read from the last job that made a request, its log when it was not
  recorded) is not resumed, since every request of a resume re-reads all
  of it. The rework then starts a new session with a tight brief: the
  refusal's exact failure, the branch's diff stat against main, the
  criteria, the handoff and the issue's last 10 notes (`submitted` notes
  left out), and it is told not to explore again. A run after a stop (its
  ceiling, a stall, its time limit) is still told what the work was sent
  back for, findings included, and then why the last run stopped; a first
  build that was stopped carries on with the issue's criteria. Every
  rework brief lists a review's blocking findings in full (lens, file and
  line). The job's data says which was chosen and why (`session_choice`).
- **Token limits.** Two fixed settings, for every build job, the first
  build as well as rework and any resume, on this PC or on an agent.
  Cache reads and subagents count. Neither follows what recent builds
  read.
  - **Stuck**: a build that reads `stuck_tokens` (5,000,000) and changes no
    file is stopped, and told so in its own session: say what blocks you,
    then commit what holds, or leave a question or a handoff. That first
    time is not charged (event `build` `warned`). If it happens again
    before the issue moves on, it is a stop like any other, with cause
    `stuck`, and the next run is a fresh session. A change is a new commit, a
    change to a tracked file, or a new or changed untracked file; ignored
    files do not count. aiq looks at the files at each fifth of the limit. A
    build waiting for a command it left in the background is never stuck.
    `stuck_tokens = 0` turns this off.
  - **Token ceiling**: a build session that has read `build_tokens_max`
    (15,000,000) is stopped even while it changes files
    (`stopped at the token ceiling: N tokens read, over the limit of M
    (build_tokens_max); ...`; older aiq wrote `stopped at the rework
    ceiling: ...`). A run that carries on in the same session after a stop
    carries the count on; a fresh session or a rework starts at 0.
    `build_tokens_max = 0` means no limit.

  A build stopped at the ceiling is carried on in a new session on the same
  branch, as after any
  stop (a second stop for the same cause, or a fourth of any, goes to
  `stop_advice` or blocks the issue for the owner). Stops are counted per issue since its last submit, its last
  block or your last action on it, so a rework or a retry does not start
  the count again; after triage's retry the next stop blocks it for you
  (`build stopped again after triage's retry: ...`), never for triage. A job's tokens are the whole job: a session that pauses and
  wakes (a background task ending) writes its usage once per stretch, and
  aiq adds every stretch and any requests after the last one, so the
  limits count the same way. Issues still claimed by their
  builder's session are started before new work, and so is any ready
  issue refused back to ready since its last build started, whatever its
  claim (the oldest refusal first), so a refusal that waited for a slot
  longer than its claim's lease keeps its place ahead of newer issues. It
  still passes every check a new start does (an open question, approval,
  a `wait:` note, ait's dependencies).
- **Lean worker commands.** Every command aiq runs for a claude worker
  (any job kind, first run and resume alike, and what `aiq boot-cost`
  measures) gets `--strict-mcp-config` unless it names
  `--strict-mcp-config` or `--mcp-config`, and `--tools
  Read,Edit,Write,Bash,Grep,Glob` when neither it nor `tools.<kind>` names
  `--tools`. Unless `subagents = on`, `Task`, `Agent` and `SendMessage`
  are taken out of its `--tools`. Other engines run exactly as written.
- **Role skills.** A claude worker loads only the skills its kind of job
  gets from `skills.<kind>`, never the account's other plugins and skills
  (the owner's own sessions keep them all; aiq changes no settings file).
  For a kind with skills, aiq copies each `<plugin>:<skill>` from the folder
  `claude plugin list --json` names for that plugin (the newest one turned
  on; one turned off stays off; asked once per aiq process, again when a
  skill is not found), or, when that Claude Code cannot say, from the newest
  plugin whose own `plugin.json` has that name in the Claude folder
  (`CLAUDE_CONFIG_DIR`, else `.claude` in the home folder: those synced from
  claude.ai, then installed ones), into
  the job's pack (`.aiq-skills/plugins/<plugin>/skills/<skill>`), and adds
  `Skill` to the command's `--tools`, `--settings
  {pack}/.aiq-skills/settings.json` (a per-run settings file that turns
  off the plugins and skills synced from claude.ai, the skills bundled
  with Claude Code, Claude Code's own plugin skills and every skill in the
  user's and the project's skills folders) and `--plugin-dir
  {pack}/.aiq-skills/plugins`. A plain name (no plugin) is a skill in the
  project's `.claude/skills` or the user's own skills folder, left on.
  The brief gets a `## Skills` section naming each skill it loads, when to
  use it and its limits; the brief wins where a skill says otherwise. A
  named skill not found on this PC is left out of the job and its brief; a
  job left with none starts as one of a kind with no skills. That is one
  `skills` `missing` event when it changes (`found` once all are back), one
  line in `aiq status` and one `Missing skill` item on Waits on me, until a
  job finds it or `skills.<kind>` no longer names it. A kind with no skills gets
  `--disable-slash-commands` and `Skill` is taken out of its `--tools`. A
  command that already names `--settings`, `--plugin-dir`,
  `--disable-slash-commands` or `--bare` is left as it is. Jobs handed to
  another PC take their skills with them in the pack.
- **Subagent cut off.** A build that exits 0 while a subagent it started
  is still working (the engine's exit stops it) is not finished: it is not
  submitted, and is resumed once in its session with the reason
  `subagent cut off: the engine exited while its subagent was still
  working (<what it was doing>); ...`, which tells it to finish the work
  itself. A subagent the worker stopped on purpose does not count. A
  second stop blocks the issue for the owner, as for any stop.
- **Usage limit.** A job that dies on the engine's plan usage or rate
  limit (it failed, and the engine's own result is the limit error:
  "You've hit your ... limit", "Claude AI usage limit reached", or an
  `API Error` that is a `429`, `rate_limit_error` or `usage_limit_reached`)
  did no work. A job that finished, or a failure that only talks about rate
  limits (a test of a rate limiter), never counts: it is `paused` (not a stop, never charged, never sent
  to the owner) until the reset the engine reported, then resumed; when it
  named none, "Account refused" below applies. While the engine's last usage report says a
  window is used up, no job of any kind starts, `aiq delegate --now`
  included; `aiq status` says until when.
- **Account refused.** A job that failed because the engine refuses the
  account did no work, and no issue is at fault: its sign-in ended, the
  account itself or its billing is refused, or a usage limit whose reset is
  not known. The category Claude Code names on its last message decides,
  else the words the engine's own error starts with; an issue that only
  talks about signing in never counts. A build is `paused` and carries on
  in its session; a review goes on with the run, stops and files it had;
  planning, refine, evidence, triage and retro jobs run again. Nothing is
  charged, blocked or triaged, and the breaker does not count it. A
  clean-up that fails (another program holds the folder) is tried again on
  each pass. That engine is then held on that PC. While any engine is held
  there the scheduler starts no job on it, in any project, `aiq delegate
  --now` included, and every job asks once more right before its engine
  runs, so a retry cannot slip past. Every 5 minutes one job may run as the
  test, however many ask; when the engine answers that job the hold is
  over. Each engine has its own hold: a limit on one never hides that
  another is signed out. Needs you and Waits on me show one item per engine
  only you can fix, saying what to run (`claude auth login`, in your own
  terminal); a limit has no item. `aiq resume` tests at once. A hold no job
  tested for a day is dropped (nothing uses that engine); the next refusal
  sets it again. An agent PC has holds of its own, which name it, and this
  PC goes on without it. Running jobs are left alone, and an issue blocked
  before this stays so.
- **Pre-gate check.** With `pregate` set, aiq checks a finished build before
  its review ("Pre-queue check"); with `pregate_run = off` the build brief
  asks the builder to run it instead.
- **Test keys.** The format of a `test:` key belongs to the project's gate
  (its `passed-tests.txt`); aiq knows no language's naming. The build
  brief says how to cite one: as `test_keys` prints it, or as the gate's
  passed list names it, with a line of the last green gate as an example.
  A key is one name with no spaces outside a parameterised row's own
  parentheses (`test:C.M(1,"a b")` is one key; a parenthesis that never
  closes is left out of it); a class name (the part before a test's
  last `.`) stands for every test of that class and holds when the gate
  passed at least one. At submit, a `test:` key followed by bare words
  (`test:a green gate copies`, criterion text that aiq would read as
  `test:a`) goes straight back to the builder, before any review or gate:
  `a test key has no spaces; ...`.
- **Exact test names.** With `test_keys` set, aiq runs it at submit in the
  build's folder (so a test only the branch has is listed; at most 10
  minutes, or the gate's limit if lower) whenever a criterion cites a
  test. Each `test:` key must be, exactly, a name it printed, a printed
  name without a parameterised row's arguments (`C.M` for `C.M(1,"a")`,
  which cites all its rows), or the whole class of one (everything
  before the test's last `.`: `Ns.C` for `Ns.C.M`). A key with more
  namespace in front (`Shop.Ui.DoorTests` where the list has `DoorTests`) is
  the same test when cutting that namespace leaves exactly one listed name or
  class: aiq stores the listed name and notes it on the issue. Anything else
  (two that fit, a namespace above a class, a name cut off, another case or
  separator, a method its class does not have) goes straight back to the builder before any
  review or gate: `criterion 2: test:<key> is not a name `test_keys`
  printed; names like it: ...`. The names like it are only shown, never
  applied. A row cited with its arguments is proven by that row alone, or
  by the bare name where the names have no rows of that test. When the
  listing fails, runs out of time, prints nothing or is paused (event
  `test_keys` `failed`, with its first line that says `error`, else its
  last), the names it last printed stand in, or else those the newest green
  gate passed: the namespace cut and the refusal are the same, but a name
  the submitted tree writes goes on, since those names may be older than
  the change. With neither, nothing is checked and the gate decides. A listing is not run again for the same tip and
  keys: one that failed is tried once more, after 15 minutes, and a command
  that keeps failing is paused (see "Commands that keep failing"). After the gate the same rule holds against its passed
  list (and for reusing a cached gate), with no cut: a key that does
  not hold goes back to the builder (`finish refused [evidence-keys]`),
  not to an evidence job.
- **Unknown test names, without `test_keys`.** At submit, each cited
  `test:` key must name a test one of the project's green gates passed (by
  the same rules the land check uses), or its test's own name (the part
  after the last `.`, `:`, `/`, `\` or `#`, arguments left out) must be
  written somewhere in the submitted tree (`git grep`, any case): a new
  test, or one the last gates did not run. A key that is neither goes
  straight back to the builder before any review or gate: `the evidence
  cites `test:<key>`, which no gate of this project passed and this change
  does not add; ...`. With no green gate stored yet nothing is checked;
  `submit_key_check = off` turns it off. The land check still applies.
- **A test stays a test.** For every project, a criterion whose `test:`
  key did not hold (at submit, after the gate or in an evidence job) must
  cite a test again: a later submit that cites none there, a commit
  instead, is refused: `criteria <n> cited a test that did not hold and
  now cite none; ...`.
- **Token budget.** With `budget.build` set, the worker counts the tokens
  of each engine request; at 85% it stops the engine and the job is
  `paused` for `budget_pause_minutes`, then resumed in the same session. A
  pause is not a stop and is never charged. aiq writes the issue's handoff
  as the builder (`ait handoff`): why it stopped, the task tip and the main
  it was written at, and whether uncommitted changes are left.
- **Briefs and handoffs are bound to main.** Every build brief says which
  main it was written against, and shows the issue's last handoff. When
  main has moved since that handoff (since the main it names, else since
  its time), the brief marks it stale and lists up to five of the new main
  commits. Nothing is refreshed automatically.
- **Start-up cost.** The first request's input tokens are kept for every
  job that starts a fresh engine session (`boot_tokens`). A resumed session
  (`resume.<name>`, after a stop, a budget pause or a review's rework)
  replays its earlier conversation in that request, so it is not measured
  and its `boot_tokens` is empty. Only builds are compared with
  `boot_budget`; reviews never are, since their brief carries the diff
  (up to `review_diff_lines`). What is compared is the start-up before the
  brief: the first request less the brief, counted at most (a token per
  two bytes, as dense as briefs of paths and code names get), so a long
  brief, such as a rebuild's, never trips it on its own. A build over it puts a `boot` item under
  `needs_you` in `aiq status` until a later fresh build starts under it,
  or until a tick finds it under `boot_budget` as the config says now
  (raising the budget clears an alarm it would not have raised), or until
  `aiq boot-cost` measures the build command within `boot_budget` (its
  answer then says `alarm_cleared: true`). The item does not count toward
  `needs_you_max`, so it never stops new builds by itself.
  The item gives the job, its start-up before the brief, the first
  request in all and the most its brief counted for, and says what may
  have grown: the engine's own tools, skills or
  MCP servers, the rules file or the pack. Run `aiq boot-cost` to see
  which.
- **Packs.** `pack.build.<PREFIX>` (else `pack.build`) names a folder in the
  repository; it is copied into the job's folder and its path is filled in
  where the command says `{pack}`. The role's skills go in it too (see
  "Role skills").
- **Clean room.** Off by default. `aiq clean-room on` (per project, an event
  marks the change) makes builds use `clean.<name>` and
  `clean-resume.<name>`, so the worker loads only the brief, the rules file
  and its pack. `aiq status` shows `clean_room`.
- Reviews, milestones and releases are never built.

Logs and briefs are kept under `<AIQ_HOME>/logs/<project>/<job>/`.

### `aiq start|submit|release <ID> --as <session>`

An interactive session (you, or an agent you run by hand) works an issue
through aiq's own paths. `--as` defaults to `AIT_SESSION`.

- `start` claims the issue as that session (8 h lease; a claim it already
  holds is kept), makes the task worktree on `task/<ID>`, and writes the
  same brief a worker reads to `.git/aiq/briefs/<ID>.md`. Output: `dir`,
  `branch`, `generation`, `brief`.
- `submit` refuses (4) unless the session holds the live claim, the task
  folder has no uncommitted change, and the checks before a worker's
  submit hold (commits on the branch, every criterion checked with
  evidence, progress on what a refusal named, `evidence_check`). Then
  `submitted <sha>`, `in_review` and a review child, exactly as for a
  worker; aiq reviews and integrates it from there.
- `release [--note t]` gives the issue back (the note first). A claim of
  that session whose lease ran out is given back too.

### `aiq delegate <ID>... [--now]`

Queues issues for aiq in any state (design §15) and returns at once:
nothing is claimed until a worker starts the job. The queue is kept in
aiq.db and shown on the dashboard (the Bridge's lanes and the Work page).
Each tick, after reviews, queued issues take the free worker slots first,
in the order given: idea or planned becomes a frame job (your order is the
approval); ready becomes a build (a refused one resumes its builder's
session). Not queued: in review (its review runs on the next tick anyway,
row `in review`); blocked or a decision, or ready with an open question or
without criteria (row `waits on you` with the one question). Delegations
use the project's `workers` like every other job; a claim ait refuses at
its WIP limit leaves the issue queued for the next free slot, never
dropped. Peak hours and `aiq pause` keep the queue waiting unless it was
delegated with `--now`. An issue that leaves those states (done, dropped,
blocked) leaves the queue. Rows: `queued` (with why), `waits on you`, `in
review`, `nothing to do`; JSON `{"delegated": [...], "queue": [{"issue",
"now", "at"}]}`. Each delegation is an event (`delegate`, by the owner),
as is each start (`delegate`/`started`).

### Workers and ait's WIP limits

`workers` is the one number for how much runs at once: aiq claims an issue
only when it starts a job on it, and a build paused at its budget, or one that waits for its
pre-queue check, keeps its claim without a job. ait's `wip.in_progress` is
a ceiling aiq reports, not a second throttle: when ait refuses a claim
(`WIP_LIMIT`) the issue (or the review) waits, row `queued`, and nothing else
of its kind starts that tick. The limit never holds finished work: a
reviewed issue is gated and lands whatever it says. The Bridge shows a warning while `workers` is above
`wip.in_progress`; raising `workers` is enough as long as ait's limit is at
least as high.

### `aiq push [--remote r]`

The owner's push of main (default remote `origin`): `ait backup`, `ait
check --git` (problems refuse with 7), then a fast-forward-only push of
main; git refuses anything else (4) and aiq never forces. Refused (4)
inside a worker (`AIQ_JOB_TOKEN` set).

### Triage jobs

With `triage_jobs = on` (off by default), a `blocked` issue whose reason
is one of these stops gets one triage job before it waits on the owner:
`build stopped twice: ...`, `build stopped 4 times: ...`,
`review stopped twice: ...`, `review ended the
same way twice: ...`, `finish refused
[<cause>]: ...` (not a protected path, and not `[review]`: a failed-review
block stays with the owner, as triage's ruling only sent it back for yet
another round), `aiq fault: ...`, and a
`question: ...` that blocked it because frame jobs are off (with them on,
the planner takes the question; each question goes to one of the two).
Never an owner stop, a wait on another issue, `finish held twice`, a
protected path, the breaker, approvals or spend.

- **Its proposal.** The worker reads the stop, the issue, its newest
  notes and the `decisions` file as main has it, and writes to
  `AIQ_PLAN`: `action: <a>`, `why: <one sentence>`, and for `decided`
  `rule: <a line of the decisions file>` and `answer: <the ruling>`, for
  `split` `split: <title>; <title>`. Allowed actions per stop: aiq fault
  `retry`/`owner`; build `retry`/`decided`/`split`/`owner`; review
  `review-again`/`owner`; red gate `regate`/`decided`/`split`/`owner`;
  other refusals `decided`/`split`/`owner`; question `decided`/`owner`.
- **Checked, then applied once.** Anything else, a `decided` whose rule
  is not in the decisions file on main, advice to prove a criterion that
  must keep a test with `file:`, `commit:`, `review:` or `check:` (it goes
  to you: `triage advised proof the gate refuses: ...`), or an issue whose
  stop, claim or branch tip changed while triage ran (row `stale`) applies
  nothing.
  `retry` and `review-again` make the issue `ready`; `regate` puts it in
  review on its branch like `aiq regate`, but as aiq (`triage: gate again
  ...`), so a second red still blocks it; `decided` adds the note
  `answer: <ruling> (triage job <n>, from the decisions file: "<rule>")`
  and makes it ready. A triage answer never starts the refusal count
  afresh. `split` adds a `triage: proposes a split` note and, like
  `owner`, leaves the issue with the owner, with triage's words on its
  Waits on me item. Each stop is triaged once.
- **Caps.** `triage_max` jobs per issue, `timeout.triage`,
  `budget.triage`, free worker slots only. A job lost to aiq's fault is
  not counted and runs again, up to `fault_retries`. If `tier.triage`
  resolves to the model that last built or reviewed the issue, triage runs
  on `tier.deep`'s model, or else `tier.standard`'s, whichever differs; only
  when all three are that model does no job start (row `skipped`).
- **Waits on me.** "Decided for you" lists the rulings of the last 3
  days, each with Overrule: while the issue is not done, it goes back to
  `blocked` with the stop it had (`the owner overruled triage job <n>:
  ... wake: owner`) and is not triaged again; once done, a follow-up idea
  is filed instead. Overrule is refused (`BUSY`) while a worker holds the
  issue. These rulings are not open items: the badge and `needs_you_max`
  count, as before, only blocked issues that wake the owner and the
  standing alarms. An answer you give to a stop triage left with you
  comes back as a suggested decisions-file line to copy and edit.

### Frame jobs

- **Questions** (`frame_jobs = on`; off by default). A worker that needs an answer releases its issue with a
  `question: ...` note. The issue is not built again until a later
  `answer: ...` note. With frame jobs on, a planning job answers it (note
  `answer: <text> (frame job <n>)`, row `answered`), and the next build's
  brief lists the questions and answers. With them off, the issue is
  blocked `question: ... wake: owner` at once (it is never rebuilt in a loop).
- **Planning when idle** (`frame_when_idle`, on by default). Building
  comes first: when a worker slot is still free after every buildable
  issue has started (and nothing holds new builds), the next issue
  `ait next --frame` offers (idea or planned, approved for framing in ait,
  or approved by the owner in aiq: see "What aiq may build or plan"),
  in its order, that no agent filed and that has no children yet gets one
  planning job in a checkout of main (row reason `a worker was free and
  nothing was ready to build`). aiq files the children it proposes as
  ready issues under it, with their `needs` links and the note
  `origin: agent frame job <n>`; they inherit the parent's approval, and the
  brief forbids outcomes beyond the parent's. The parent gets
  `framed into ...` (an idea moves to planned) and is never planned twice.
- The planner writes `child: <title> | <outcome> | <criterion>; ...`,
  `needs: <n> <m>`, `answer: <text>` or `owner: <question>` lines to
  `AIQ_PLAN`. `owner:`, or nothing usable, blocks the issue for you.
- A child line may end with `| review: <tier>`: `light` when a reviewer
  only has to confirm mechanical work (comment wording, renames, moves, a
  rule a named check proves), `deep` when it must judge behaviour or design.
  aiq files it as the child's ait `reviewer`, so its review runs on that
  tier (still never on the builder's own model; a high-risk issue still
  gets its second pass). A name that is not a tier is ignored and the
  default applies (built-in tiers in any case, the config's own as spelled).
- A child line may also carry `| tier: light|standard|deep`, the tier that
  builds it (filed as the child's ait `agent`), and `| risk: low|standard|high`
  (filed as the label `risk-low`, `risk-standard` or `risk-high`;
  `risk-low` gets no review beyond the gate, `risk-high` a second review
  pass). The fields come after the criteria in any order:
  `child: <title> | <outcome> | <criterion>; <criterion> | tier: light |
  risk: high | review: light`. aiq reads them from the line's end back to
  the first field that is not one of the three; each counts once (of
  repeats, the last wins). Only the value's first word counts, in any case
  (`Tier: Light / medium.` is `light`; `risk: risk-high` is `high`). A tier
  other than the three built-in ones, or another risk, is ignored and the
  default applies, and the plan is still filed. With
  `tier: deep` and no `review:`, the review runs on the standard tier, as
  for any deep-built issue. The `frame` `framed` event lists each child's
  filed `tier`, `risk` and `review`, and what the planner `asked`. When the asked tier's model is the one that
  built the issue, aiq takes the first tier (deep, standard, light, then the
  config's own) whose model differs; when every tier uses that model, the
  review is refused as a config error saying so.
- Children are filed in the parent's id group; when that group has no free
  number left, ait places them in another (`--group auto`), as it does for
  reviews. They are filed planned and made ready only once all of them and
  their `needs` links are in, so a half-filed plan never starts a build.
  Each child also needs whatever its parent needs (the parent's `needs`
  links, with their `--until` states), so no child starts before the work
  its parent waited for.
- A plan aiq cannot record in ait is never planned again in a loop: the
  issue is blocked for you (`aiq could not record frame job <n>'s plan in
  ait: <ait's message>. Dropped the children it had filed: <ids or none>.
  NEXT: ...`, row `blocked`), and the children it had filed are dropped.
  Until the issue changes in ait (for example you set it back to planned),
  aiq does not plan it again, even if blocking it failed (row `not_filed`).
  An issue whose children are all dropped can be planned again.
- A tick with nothing else to do still names issues it skipped, in the
  `NOTHING_TO_DO` message (`skipped <ID>: <reason>`).

### The refinery for small conflicts

When an issue in review conflicts with main (git's own merge, which aiq
always tries first, cannot join them) and an engine is set, aiq does not
charge it yet. It merges main into the task branch in the task worktree
and gives the conflicted files to one light-tier `refine` job (row
`refining`), which edits only the regions between the conflict markers and
does not commit. Then aiq:

- commits the merge on the task branch (`Merge main into task/<ID> (aiq
  refine job <n>)`) and records it as the submitted commit's successor, so
  the next integration gates and publishes it as usual (row `refined`, note
  `refine job <n> merged main into ...`);
- adds a new review when the job changed anything outside the conflicted
  regions (another file, or lines git had merged by itself); `outside`
  lists those files;
- charges the normal `conflict` rework when markers remain or the merge is
  no longer in progress;
- ends the job as `superseded` and charges nobody when the issue was
  submitted again (also the same commit) or left review meanwhile;
- sends it back without a gate (cause `broken-merge`, `ready`) when the job
  says clearly that the merged result does not build: a line `BROKEN: <file>:
  <error>` that names a file (not a folder) of the merge, the branch or
  main, and an error that does not start by denying one. The merge stays on the branch and the builder gets the job's
  words. Any other `BROKEN:` line (`BROKEN: none`) is only kept in the
  `resolved` event (`unproven`), other words are ignored, and the gate
  builds the merge;
- with `pregate` set, runs the pre-queue check on the merge (row `held`).
  Until it is over neither a gate nor `aiq land-now` takes the issue. A
  failure that main does not have sends it back (cause `broken-merge`,
  `ready`) without a gate. A check that was lost runs once more; after that,
  or when it decides nothing, the gate decides.

One refine job per submitted commit: a second conflict at the same commit
is the normal rework. Without an engine, conflicts are charged as before.

### The retrospective

Every `retro_every` publishes, or a week after the last one (the clock
starts at the first pass with workers), outside `peak_hours`, one
standard-tier `retro` job runs in a checkout of main. Its brief is a digest
aiq computes from aiq.db since the last retrospective (publishes, refusals
by cause, evidence holds, jobs by kind and outcome, gates) plus the issues
blocked now; no model reads a raw log. It writes `idea: <title> | <why>`
lines to `AIQ_RETRO` (at most five). aiq files each as an idea under the
prefix of the last published issue (else `bug_prefix`), as the
`<session_prefix>retro` session, noted `origin: agent retro job <n>`
(row `filed`). These are agent ideas: `ideas_per_day` caps them and none
is built or framed until you promote it. The job changes nothing itself.

### Agents do not authorize their own work

- An issue added by an agent session (`<session_prefix>build-`, `verify-`,
  `evidence-`, `frame-`, `refine-`, `retro`, per ait's activity log) and made ready by an agent
  session is not built (row `skipped`) until a non-agent session (you)
  makes it ready, unless `auto_promote = on`. aiq's own filings, such as
  the main-red bug, are not agent work.
- Ideas agent sessions file beyond `ideas_per_day` in 24 hours are dropped,
  with the reason (row `dropped`).

### Tooling work waits for the owner

Work on the gate, its checks or aiq's config is built only on the owner's
go, before a worker is spent on it (in two weeks, 28 of 268 built issues
changed protected paths and waited 238 hours for an allow, 2026-12-01..14).

- **Which issues.** One labelled `tooling_label` (default `tooling`), or
  whose title, body or criteria name a path (a word with `/` or `\`) that
  a protected glob matches (`protected_paths` and the paths aiq always
  protects), a folder such a glob lies under, or a root file a glob names
  exactly (`AGENTS.md`). The text match is a prediction: the item names
  the path it found. `tooling_label = off` (or empty in the file) turns
  this off.
- **Not built, planned or started without the go.** Dispatch skips it
  (row `skipped`, `tooling work waits for the owner's go (<why>). NEXT: aiq
  approve <ID>`) and looks past it (ait is read 100 issues deep), an idle
  worker does not plan it, and `aiq start` refuses it. The go is `aiq
  approve <ID>` or **Build it** on Waits on me (recorded once; refused
  inside a worker), a delegation (`aiq delegate`), or the go of its
  parent; it also counts as the owner's promotion of agent work. Work aiq
  built before (a rework, a resume) and aiq's own filings never wait.
  **Drop it** drops the issue. The built change still waits for `aiq
  allow` before its gate, as any protected change does.
- **Filed work is labelled.** Children a planning job proposes and ideas a
  retrospective proposes that name a protected path are filed with the
  label.
- **Needs that belong in aiq.** The planning and retro briefs list the
  protected paths and ask for a need that is not specific to the project
  (rechecks, flaky tests, review inputs, gate time, CI results) as an
  `aiq: <title> | <why>` line instead of a child or idea. aiq files nothing
  for it: up to five per job show on Waits on me with the review points,
  as "For aiq", one at a time, with **Noted** (listed under "Noted for
  aiq", the last ten), **Later** and **Drop it**. A planning job that
  proposes only such lines leaves its parent noted `framed into no issue`
  (not planned again, not blocked); a retrospective that does ends `ok`,
  and files at most five proposals of both kinds.
- The idle alarm does not count tooling work waiting for the go as ready
  work.

### Verified-repair memory

When an issue that was refused lands, aiq records each refusal cause it
overcame with the refusal, the files the landed change touched and the
commit it landed in (event `repair`). A rework brief for a refusal lists up
to three such records of the same cause, most files in common with the
branch first, then the most recent, each on one line: the issue and its
title, why it was refused (its first 160 characters) and the commit it
landed in, to `git show` when the worker needs more. The files are used
for the ranking only, never listed. Only landed (gate-verified) work is
recorded.

A rework brief after a review lists the review's findings once, in full,
under "What the review found"; the reason it gives for the resume stops
before them.

### `aiq clean-room [on|off]`

Shows, or sets, the clean room for this project (see Workers).

### `aiq lint-prompts`

For every `prompt.*` file: its lines, words, and the lines that are
prohibitions ("never", "don't", "do not", "must not"). The referee's rules
are enforced in code, so a prompt with more than `prompt_prohibitions_max`
of them fails (exit 7).

### `aiq boot-cost`

Runs every `engine.*` and `clean.*` command once in the repository with a
one-line brief, made lean as a worker's is (see "Lean worker commands"),
and reports the input tokens of its first request, less its one-line
brief counted as a build's alarm counts a brief: what
every worker pays before it reads its task. The plain command
(`engine.claude`) is measured as a build runs it; then, once per distinct
command, as each other kind of job runs it, named by what makes it differ:
its tools (`engine.claude + tools.verify`) or its skills
(`engine.claude + skills.verify`). Each row says which skills it loaded
(`skills`) and which it named but this PC lacks (`skills_missing`). Run it on the PC where the
workers run; it calls the model. Logs go under the repository's
`.git/aiq/boot-cost/`. A command that exits non-zero (not signed in, a
wrong path) measures nothing: aiq refuses with exit 7 (`CHECK_FAILED`),
naming the command and its log. An engine's own placeholder messages
(`<synthetic>`) are never counted as a request. When the largest
`engine.*` command measures within `boot_budget`, a standing start-up
cost alarm is cleared (`alarm_cleared: true`).

### `aiq prohibitions`

The prohibition-list comparison (design §16, item 24). With
`prohibition_trial = on`, each issue falls in one arm by its id (every build
of an issue in the same arm): `with` keeps the block between the lines
`<!-- prohibitions -->` and `<!-- /prohibitions -->` of `prompt.build`,
`without` drops it (the marker lines never reach a brief). The command
reports per arm the issues built, those published, build tokens per publish
and the redo rate (issues refused at least once). Turn the trial off to end
it; nothing else changes.

## Reviews and checks

### One review per submission

A submission is one `submitted <sha>` note. The same commit submitted again
is a new one, and so is a refine job's merge that changed more than the
conflict. aiq records which submission each review it adds is for:

- **A pass counts only for its own submission.** Until the current one's
  review has passed, the issue waits, whatever earlier reviews said.
- **Older reviews are dropped.** An unfinished review aiq added for an
  earlier submission is dropped (`superseded by the submission <sha>`,
  event `verify` `superseded`) once the current one has its own. If a
  reviewer is reading for it, the reviewer is stopped: its remarks for
  later are kept, its verdict changes nothing, and its job ends
  `interrupted` with cause `superseded`.
- **A review a person added** is never dropped, and must pass too.
- **A gated merge is checked again just before main moves.** If an issue in
  it was submitted again, or its reviews no longer hold, the merge leaves
  the queue (`dropped`, `cause` `submission-changed`, event `publish`
  `submission-changed`); the others in it are gated again. If ait cannot be
  asked, the merge waits (`held`, `cause` `tracker`). What you landed with
  `aiq land` is yours and is not checked. A merge that was queued before
  aiq kept this is checked by the issues its merge commits name.

An issue whose reviews were all made by hand, or before aiq kept these
records, needs every one of them done, as before.

### Blind review

Each tick, before new builds, an open review child nobody holds whose
issue is in review is reviewed by a headless worker:

- **A different model.** The review's tier is set at submit: the issue's
  `reviewer`, else `deep` (or `standard` when the build was deep). ait is
  only ever given a tier: a `reviewer` that names an engine or a model
  (`codex`, `opus`) becomes the tier whose `tier.<t>` uses it, else the
  default; then
  `tier.<t>`. If that is the builder's own engine and model, the other of
  deep and standard is used. The command is `verify.<name>`, else
  `engine.<name>` (`clean.<name>` in the clean room), always a fresh
  session, as `<session_prefix>verify-<REVIEW>`, in a detached checkout of
  the submitted commit, `<worktrees>/verify-<REVIEW>`, removed afterwards.
- **Only the branch's own work.** After a branch merged main and another
  branch that landed since, main and it have several common ancestors, and
  git's plain diff shows work main already has. The base the reviewer gets
  is all of them merged, a commit aiq makes and keeps under
  `refs/aiq/base/<ID>` until the issue closes; it stays the same between
  rounds. Where those ancestors conflict it is one of them, and the brief
  says the diff may show work main already has.
- **Blind by construction.** aiq writes the brief from the goal and parent,
  the outcome, the criteria with their evidence keys, the base commit, the
  diff and the cited tests. No note or handoff of the builder's is in it,
  except one a `review:` proof names.
  The diff is shown file by file, whole files only, while it fits in
  `review_diff_lines`; a file is never cut in the middle. Every changed
  file that does not fit is listed under "Files not shown above", followed
  by commands that show them a folder at a time (`git diff <base> <tip> --
  '<path>' '<path>' ...`, each path named in single quotes, each command
  sized to print about 600 diff lines at most), and the brief says every
  changed file must be read before a pass.
  Files matched by `review_skip`, or marked `linguist-generated` in the
  change's `.gitattributes`, are not shown and not required; the brief
  lists them under "Files left out". Files the change deletes are listed
  by name under "Files deleted": their old content is not shown and they
  are never required, since nothing is left to read but the deletion. It asks for four lenses (criteria, tests,
  wired, reuse and legibility) and "does the diff do anything beyond the
  outcome?", and `prompt.verify` if set.
- **The project's own lenses.** With `review_rules`, the project's rules
  file (as the change has it) is in the brief, they win over the
  reviewer's taste, a sixth check asks that the change follows them, and a
  `rules` finding names the rule it breaks; like any finding it fails the
  review. With `review_facts`, the output of the project's own command
  (say, a list of the symbols the diff adds that already exist) is in the
  brief as facts to check against. aiq's brief carries no project's
  conventions itself. The rules add about 50 words plus at most
  `review_rules_lines` lines; the facts about 30 words plus at most
  `review_facts_lines` lines.
- **aiq acts on the verdict.** The worker writes `verdict: pass|fail`,
  `summary:`, `finding: <lens> | <where> | <what>`, `scope:` and
  remark lines (`bug:`, `gap:`, `tidy:`, below) to the file in `AIQ_VERDICT`. Pass: aiq closes
  the review as the reviewer (`ait done --ran <model>`; findings are
  noted). Fail (at least one
  finding): the review is dropped and the issue goes back to ready with
  `finish refused [review]: <summary>; findings: ...`; its rework resumes
  the builder's session with the findings. A `verdict:` line that says
  neither `pass` nor `fail` is no verdict. Rows: `started`, `reviewing`,
  `passed`, `changes requested`.
- **Remarks never block, and each says what it is.** What breaks no
  criterion, test, wiring or rule is a remark, not a finding; when only
  remarks are left the verdict is `pass` (a `fail` that names no finding,
  or only `none`, is no verdict, and the review runs again). `none`,
  `n/a`, `-` and an empty text are no remark. aiq records the remarks of
  every verdict file once, also when the verdict itself cannot be used or
  the reviewer's process died (a half-written last line is left out), and
  tells the next review of the issue not to repeat them. The same words
  count again only under a weightier kind (`tidy`, then `bug`, then `gap`). The brief
  names the project's own checks (`check.<name>`), so that nobody remarks
  on what they cover.

  | Line | Means | What aiq does |
  |---|---|---|
  | `bug: <where> \| <when> \| <what goes wrong>` | wrong behaviour the criteria do not cover | asks the owner |
  | `gap: <where> \| <what the parent promises> \| <what is missing>` | the parent issue's outcome will not hold | keeps the parent open |
  | `tidy: <where> \| <what>` | style, naming, wording, a copy (at most three) | stores it, asks nobody |

  In doubt a remark reaches the owner: a `followup:` line, a passing
  verdict's `finding:` and a `gap:` with a part missing count as `bug:`.
- **Bugs wait on the owner, side by side.** Waits on me shows them in
  "Review points", those about the same issue and file together (at most
  10), each with its own answers: **File it as an issue** (`Review point
  on <ID>: <what>`, state `idea`, discovered from the reviewed issue,
  `--group auto` on an ait that has it), **Later** (asked again after
  those waiting then) and **Drop it**. **File these together** makes one
  issue of the ones shown. One whose filing was cut off by a crash is shown
  again; filing it again finds the issue made the first time. Points are not open items: they never count
  toward `needs_you_max` or hold builds. The Bridge counts the remarks put
  to the owner, per 100 publishes.
- **A parent never closes quietly over a missing promise.** The review
  brief shows the parent's outcome (up to 40 lines) and its other issues.
  Before the parent's last open child is closed (landed, or dropped on the
  dashboard), aiq files one issue under it, `Check what reviews said is
  still missing from <ID>`, with a criterion for each gap; it is ready at
  once and holds the parent open. A worker that finds every promise kept
  already cites the tests and commits nothing: aiq closes the issue when
  the green gate of main as it is now passed every cited test (`holds on
  main at <commit>`); any other proof counts as no commit, as before. Only
  the issue aiq recorded as the parent's check may close this way. A
  gap goes to the owner instead, as "promise not kept", when the reviewed
  issue has no parent, the parent's check does not ask about it, the parent was
  closed anyway (seen on the next scheduling tick), or ait refused the
  filing three times (its last child then closes, and a check issue that
  could not be made ready is dropped). Until then a drop on the dashboard
  is refused with the reason. The gaps of a dropped
  parent are dropped with it. The Work page shows `kept open: <n>
  promise(s) to check` on the parent.
- **When a failed review waits for the owner.** A second failed review is
  a repeat only when it upholds an earlier round's finding: then it is
  blocked at `refuse_blocked_same`, as before. A fail with only new
  findings goes back to the builder, until `review_rounds` failed reviews
  (or `refuse_blocked_total` refusals of any cause) since the owner last
  answered. The refusal of a repeat ends `; earlier findings still hold:
  R1.2, ...`. The same rule decides which failed reviews the breaker
  counts as wasted: only a repeat.
- **Comment-only findings get one more round.** A failed review whose
  findings are all about comments or docs (each finding's lens is `docs`
  or `comments`, or its file is `.md`, `.txt`, `.rst` or `.adoc`, or every
  line it points at in the reviewed tip is a comment or blank) goes back
  to its builder once more even past `review_rounds`, once per issue; the
  refusal ends `; the findings are all comments or docs: one more
  automatic round`. A repeat finding, `refuse_blocked_total`, or a second
  such refusal still waits for the owner. `review_comment_round = off`
  turns it off.
- **Every listed file is read before a pass.** aiq checks what the
  reviewer's commands printed, in its engine log: a file counts as read
  when a successful tool result holds its `diff --git` header with its
  change after it (so a folder, glob or variable path counts, also beside a
  `--stat` in one command, but not a `--stat` or `--name-only` alone, a header with nothing after it, or the last
  file of an output the engine cut short), or when the session read the
  file itself from its start. A pass given without reading one of the
  listed files is not usable (the reason names them), so the review starts
  again as below. An engine that logs tool calls but no results is judged
  by its commands' text (a read of the file, `git diff`/`git show` or a
  file printer naming it, or a whole `git diff` with no paths); one that
  logs no tool calls is taken at its word: its verdict names each listed
  file on a `read: <path>` line.
- **A concrete fail is acted on even with files unread.** A fail with at
  least one finding that names a file and line (`<lens> | <file>:<line> |
  <what>`), where the file is in the change and is not one the reviewer
  left unread, goes back to the builder at once. A `scope:` line or a
  finding with no line is not enough. On a `risk-high` issue such a fail
  still gets its refutation pass; if that refutes every finding, the
  change does not pass on it: the review runs again, as a reviewer that
  left no usable verdict.
- **A review reads; it does not run.** The brief says the gate builds the
  change and runs every cited test after the review, so the reviewer runs
  no builds or tests (their output filled reviewers' context with
  400,000 to 1,900,000 tokens per review) and judges from the whole diff:
  the part shown and every file listed as not shown. It may
  open other files and search the codebase, to check whether what the diff
  adds already exists.
- **A re-review knows its history.** From the second review of an issue
  on, the brief adds "Earlier review rounds" (the findings each earlier
  failed review upheld, each with an id `R<round>.<n>`; the reviewer
  writes `earlier: <id> | holds`, `fixed` or `withdrawn` for each, and one
  it does not mark counts as still holding), "What the rework changed" (the diff from the last
  reviewed commit to this one, up to `review_diff_lines`) and "How to judge
  a re-review": an earlier finding that still holds fails the change, and
  so does anything the rework broke (a failing criterion, a weakened test,
  unwired code, a broken rule); a new point about code the rework did not
  touch, or one that breaks none of those, is a remark, so each
  round no longer starts from scratch (one issue took eight builds of
  fresh findings, another four review refusals of new nits).
- **The owner's rulings.** The brief has "The owner's rulings on this
  issue": every `answer:` or `owner:` note the owner wrote (not one an aiq
  session wrote, such as a planning job's answer, and not `owner: gate
  again`), each after the `question:` it answers, as part of the outcome.
  Builder notes and handoffs stay out, unless a `review:` proof names one.
- **Files left unread are supplied.** When a review's verdict leaves
  listed files unread, the review runs again, uncharged, with those files'
  diff shown whole in its brief (beyond `review_diff_lines`, which still
  applies to the rest); the earlier run's spend stays on its job (row
  `resumed`, reason `...; reviewed again with their diff in the brief`).
  Only as many as fit the reviewer's context (`context_tokens` less
  `context_margin_tokens`, the last brief's size less the diffs it showed
  whole, plus each file's diff; a diff git cannot show never fits) are
  supplied; the rest stay listed to read with git (reason `...; reviewed
  again with the diff of <n> of them in the brief ...`). Files an earlier
  passing round proved read (by its commands, or shown whole in its brief)
  are listed under "Files read in an earlier round" and not required
  again, as long as the submission is the same: a new tip starts over.
  Another round runs only while it asks for a file no earlier round asked
  for; after that, files left unread are
  a stop as below. When not one unread file fits, no round is started: the
  review is `blocked` at once with `review stopped: ...; the brief with the
  unread files' diff (<size>, about <n> tokens) does not fit the
  reviewer's context ... wake: owner`.
- **The engine's own error is named.** When an engine exits after an
  error result (a prompt too long, an API error), the reason a job stopped
  carries its text: `it wrote no verdict (the engine exited with code 1;
  engine said: Prompt is too long ...)`, at most 200 characters of it. The
  engine's words never decide what aiq does next: only the part before
  `; engine said:` is read for that.
- A reviewer whose worker vanished is started again uncharged (see "A
  worker that vanished" above).
- A reviewer that leaves no usable verdict is started once more, fresh
  (keeping which files earlier rounds supplied and which passing rounds
  proved read, so its rounds still end); a second time the review is
  `blocked ... wake: owner`.
- **The same end twice waits for you at once.** Each review that ends
  without a usable verdict records how (`no-verdict`, `bad-verdict`, or
  `unread` with how many files it left unread). When no read round can
  supply a file not supplied before, and a review ends the way an earlier
  review of the same submission ended (the last one with that kind of end,
  so alternating ends still meet), with nothing gained (for unread files:
  no fewer of them), it does not start fresh: it is `blocked` with `review ended the same way twice: <why> wake:
  owner`, uncharged (event `verify` `blocked` with `repeat: true`). This
  holds across your release of a blocked review: released unchanged, one
  more such end is enough to bring it back to you. A new submission starts
  over.
- **Risk-high: a refutation pass.** When the review of an issue labelled
  `risk-high` fails, a second fresh job (same session, `AIQ_KIND=refute`)
  gets only the change and the numbered findings and writes `upheld: <n>`
  or `refuted: <n> | <why>` lines. Only upheld findings (and any it did not
  answer) fail the change; if every finding is refuted, the review passes
  ("every finding was refuted"). Row `refuting`.
- **Risk-low.** An issue labelled `risk-low` gets no review beyond the gate:
  aiq closes its review at once (`risk-low: no review beyond the gate`).

### Recheck

With `recheck` set, the rework of an issue whose own gate went red is
checked on the tests that failed before it is reviewed or gated again.
The build's worker runs it after the engine ends, so no tick waits on it:
on the rework's tip merged with current main (as the gate builds it), in a
detached worktree `<worktrees>/recheck-<ID>` that is removed afterwards,
with `GATE_CITED_TESTS` (the failing tests, never a holdout check's),
`AIQ_BASE`, `AIQ_TIP` and `GATE_RESULTS_DIR`, within
`gate_timeout_minutes`. The command writes `passed-tests.txt` and
`failed-tests.txt` as the gate does. The result is kept in the build job
(`recheck_result`) and on its `build submitted` event (`recheck`):

- **reproduced** (a named test in `failed-tests.txt`): the build goes back
  to its builder with `the recheck on the rework merged with main still
  fails <tests> ...` and the log's last lines, as a stop (a second stop
  goes to the owner). No review or gate is spent;
- **green** (exit 0, every named test passed): on to review; the full gate
  still runs. A rework that touched none of the named tests' files is not
  refused as "no progress";
- **not run** (exit 0 without the named tests, a conflict with main, or a
  build that ran on another PC) and **error** (it failed naming no test,
  or ran out of time): on to review as without a recheck.

The files `recheck` names are protected, like the gate's. The
project writes the script; aiq only runs it.

**In a red gate.** With `gate_rerun` on, a red gate that names 1 to 20
failed tests, and reports no machine fault, has those tests run again by the
same command at once: in the gate's worktree on the same tree, at normal
priority, up to three times (only the tests still open each time).

- A test that fails all three times is real. The red names only such tests,
  and no flaky-test rule excuses it, also when it was flaky before. Main is
  still checked first where main may be the one that is red.
- A test the change touches or cites must pass all three times. For any
  other, one pass shows that it varies.
- All pass, the first time: the gate is **green** if it wrote
  `gate-result.json` for this run (below). The holdout then runs as after any
  green gate, and is never run again itself.
- All pass otherwise: nobody is charged and the same tree is gated once
  more; a batch is not split.
- No clear answer (the command failed, or did not report a test): the red is
  read as without a rerun.

`gate-result.json`, written to `GATE_RESULTS_DIR` by the gate after its last
step, is its word that nothing else was wrong:

```
{"run": "<AIQ_GATE_RUN>", "tree": "<AIQ_TREE>",
 "failed_tests": ["CartTotalsTests.AddsTax"], "not_run": [], "other_failures": []}
```

`failed_tests` must list the same tests as `failed-tests.txt`, `not_run` the
steps skipped or cancelled, `other_failures` every step that failed for any
other reason. A missing field, another run or tree, or a non-empty second or
third list is no proof. `AIQ_TREE` is the tree being gated.

The `gate` event keeps `rerun`: `rounds`, `still`, `cleared`, `result`
(`green`, `flaky`, `failed` or `undecided`) and `why`. Each test that passed
again counts as a confirmed flaky pair and towards `flaky_bug_reds`.

### Pre-queue check

With `pregate` set, a build that finished with every criterion proven is
checked before it goes to review. The check runs in a process of its own at
worker priority, on the tip merged with current main, in the worktree
`recheck-<ID>`; at most two run on the PC at once. Its worker slot is free
meanwhile (row `held`, `its pre-queue check runs`). `pregate` gets the
variables `recheck` gets and may write the same result files.

- **It fails, and main passes it:** main is asked about the failed tests
  alone, with `recheck` (a test main does not have, in a file the change
  adds, is the change's own); without `recheck`, or when no test is named, main runs the whole
  `pregate`. The build goes back to its builder with
  the step, the error and the log's last lines, as a stop. No review or gate
  is spent. Main's own result is kept per main commit.
- **Main fails it too** (aiq knows so already, or `recheck` says so) **or
  gives no answer, the machine failed** (`environment.txt`, or the words
  a red gate is read by)**, it conflicts with main, or `pregate_minutes` are
  over:** nobody is charged and the build goes on to review.
- **It passes:** with `recheck` set, the tests that belong to test files the
  change adds (by name, from the cited and the passed tests) run `burn_in`
  more times. One failure sends the build back, naming the test.

The merge a refine job made of a conflict gets the same check
("The refinery for small conflicts").

The result is kept for the commit and the command, so an unchanged commit is
not checked twice.
When it runs out of time, its reason names the tests that had failed by
then. When 3 of the last 5 checks ran out of time, the next builds skip the
check (reason `not run: ...`) until it is tried again. `aiq stats`
(`prechecks`) shows how many ran, passed, were sent back or decided nothing,
and why.

### Commands that keep failing

`test_keys` and `pregate` are the project's own programs. When `test_keys`
fails with the same last error line on three issues, or 3 of the last 5
`pregate` checks run out of time, on more than one issue, the command is the cause, not the changes.
aiq stops running it for 15 minutes, tries it again, and waits twice as long
after each failed try, at most an hour. Work goes on without it (cited tests
are checked against the names it last printed) and the gate decides. `aiq status` says so (`NEEDS YOU: The project's `test_keys` command
keeps failing: ...`), Waits on me has a `Broken command` item with the error,
how often and since when, and the retro gets a line. The item clears when an
issue the command had failed on passes, when `pregate` is back in time, when
its line in the config changes, or a day after the last failure. A success on
another issue only ends the pause.

### Holdout checks and evidence jobs

- **Holdout.** With `holdout` set, it runs after every green gate, in the
  gate worktree on the same tree (`GATE_RESULTS_DIR` of its own). Red, the
  gate result is red: failures show as `holdout:<key>`, and the issue is
  refused like any red gate. Its checks are in no brief, so workers never
  see them; keep its script outside the repository (a relative script path
  is protected by default).
- **A held issue is not gated again** until its submitted tip or its
  evidence changes (a protected-path hold is checked each tick, for
  `aiq allow`). Row: `held: <the hold's reason>; it is gated again once
  its tip or its evidence changes ...`. The `STALLED: gate wait` line of
  `aiq status` says the same for a held issue.
- **Misspelt keys after a green gate.** A `test:` key that names no
  passed test, but whose letters and digits (case and separators set
  aside) are those of exactly one passed test, or of its part after a
  `.`, is re-pointed by aiq to the gate's name with no model and no hold
  (`ait criteria --check --force`; note `evidence re-pointed by aiq to the
  gate's names: <n>: <old> -> <new>`; event `evidence repointed`). Two or
  more such tests are never picked: the issue is held. A hold names, for
  each key, the passed tests named like it (`the passed tests named like
  it: ...`): close spellings, a class the key begins, the same test under
  another class, and names sharing most of their words.
- **Evidence jobs.** An issue held in review because its evidence does not
  hold (not a protected path) gets one light-tier job (`tier.light`), as
  `<session_prefix>evidence-<ID>` in a detached checkout of the submitted
  commit. Its brief has the criteria, the hold, each key that names no
  passed test with its candidates from the gate's passed list, the tests
  the last gate passed (for a suite of over 300 tests, only those named
  like a cited test), and the gate's failed list (a test is red only when
  that list names it), and asks for keys exactly as the gate wrote them
  (and names `test_keys` when set); it writes `<n>: <evidence>` lines to
  `AIQ_EVIDENCE`. aiq reads them against the passed list as above, applies
  them (`ait criteria --check --force`), notes `evidence re-pointed by
  aiq`, and the next integration uses the cached green gate. No new
  review: when the submission is still the commit the job read and the
  re-point only moved criteria off `review:`/`file:` proof (onto a test
  the gate passed), the review's verdict stands. A re-point that adds a
  `review:` or `file:` proof the reviewer never saw still holds the issue
  (`review proof changed after its review`), as does one by anyone but
  the job, or onto anything but a `test:` key. A job whose issue was
  submitted again while it ran writes nothing (row `stale`). A planning
  job's answer to a builder's question does not restart the count of
  refusals; only the owner's does. An evidence job never trades a test for weaker proof: a line that leaves a criterion that cited a test with no `test:` key sends the issue back to its builder (`an evidence job took the test proof off criteria ...`) and writes nothing. A job whose issue was submitted again refuses nothing either. A job with nothing usable, that writes back the evidence the
  criteria already have, or whose keys still name no passed test, does
  not wake the owner: the issue goes back to its builder (`finish refused
  [evidence-keys]: the gate is green but test keys name no passed test:
  criterion <n> `test:<key>` (candidates: ...). ...`), with a note
  `evidence unchanged (job n)` or `evidence not re-pointed (job n)`. A
  second send-back for the same cause blocks it for the owner, like any
  repeated refusal. A second, different hold of the same submission
  blocks it too (`finish held twice`); a new submission starts afresh.

### The gate canary

With `canary_commit` set to a commit the gate must fail (for example a tag
on a commit with a deliberately broken test), each tick checks whether
`canary_hours` have passed since the last canary. If so, it runs the gate on
that commit in the gate worktree (`AIQ_CANARY=1`, no cited tests). Red is
`ok`. Green is an `alarm`: the gate may be catching nothing, and
`aiq status` shows it under `needs_you` until a later canary run is red
again. No model is called; main is never touched.

## The dashboard and the numbers

### `aiq serve [--port n] [--lan [--lan-port n] [--bind addr]]`

The dashboard, on `http://127.0.0.1:<port>/` (default 7420; `--port 0`
picks a free one). The first line it prints is `{"url": ...}`; it runs until
stopped. It answers only requests addressed to `127.0.0.1`, `localhost` or
`[::1]` (the Host header); any other name gets `421`, so a web page cannot
reach it by pointing its own name at this PC.

**From other devices (`--lan`).** The plain dashboard stays on 127.0.0.1;
`--lan` also serves the same page and buttons over HTTPS (TLS 1.3) on
`--bind` (default `0.0.0.0`, every network card) at `--lan-port` (default
the dashboard port + 1, so 7421). It needs a certificate and key, made once
with `powershell -File tools\make-cert.ps1` (in `AIQ_HOME\tls`, or set
`tls_cert` / `tls_key`); without them it stops with `CONFIG` and says so.
Each device needs its own token, made on this PC with
`aiq remote add <name>`. Open `https://<this PC's address>:7421/` on the
device, accept the certificate once (it is self-signed; the first line
`aiq serve` prints, under `lan`, gives its `fingerprint` to compare), and
type the token on the sign-in page. The device keeps it in a cookie only
that site may read or send (Secure, HttpOnly, SameSite=Strict), for a year.
Without a valid token nothing but the sign-in page answers (the API answers
401). Buttons work only from the page itself (`X-Aiq` header, same
origin). Updating aiq (Update, Upload, Roll back) is refused from another
device (403): do that on this PC. Connections from addresses outside
`lan_allow` (default: private ranges and loopback) are closed without a
reply. `lan` in the first line also gives the `url`, `port` and `allow`
list.

### `aiq remote add <name> | remote list | remote remove <name>`

The devices that may open the LAN dashboard. `add` makes a token (32 hex
characters) and shows it once; only its SHA-256 is kept, in
`AIQ_HOME/remotes.cfg`. A name is 1-32 letters, digits, `.`, `_` or `-`;
adding a name that exists is refused (exit 4). `remove` locks that device
out at once, with no restart. `list` gives `{"devices": [{"name"}]}`. One built-in page over a small JSON API. With more than one
project, an **All projects** pill shows every project's Bridge together.

Loading: each request runs on its own thread. The Bridge comes in two
parts at once: `/api/<p>/bridge_core` (aiq.db and git: charts, measures,
log, most tiles) paints first, and `/api/<p>/bridge_ait` (Needs you and
Gate tiles, queued lanes, the link card, stall alerts) fills in with
spinners until it arrives (`/api/<p>/bridge` is both). With an ait whose
`version` lists `overview`, the ait part is one `ait overview --json` call
(and the Waits page, stall alerts and link card read the same answer);
with an older ait it is built from the older calls. ait's answers are
kept in memory while the tracker's newest event is unchanged (checked at
most once a second, with `overview --if-head` where ait has it, else
`activity --limit 1`; kept at most 30 s); any write through aiq forgets
them. A page you open again shows its last answer at once, with a
"refreshing" spinner, while it reloads.

- **Bridge**: tiles (Needs you, Builders, Breaker, aiq errors (aiq's own
  engine errors in the last 24 h and the newest one's reason), Ship train with its ETA
  from the median gate time, Main, Gate, Machines, Ceremony), the link to
  ait (its version, call time, last good call, and mismatches), the plan
  usage the engine last reported (each window, 5-hour and weekly, with
  the share left, the reset's day and time and a countdown such as
  `in 49 h 12 min`), goal measures over the last 7 days (30 with the
  30-day range, everything with "All time") and the same length of time just before ("was", not for all time): first
  build to main (median and slowest 10%), your answers per 10 publishes,
  new tokens per publish against 30% under the `baseline` week, money per
  publish, escape, redo and reviewer reject rates, and idle slots with
  work ready as a share of the scheduled slot-hours; lanes (running jobs, then queued ready issues,
  dimmed), charts over 24 h, 7 days, 30 days or all time (builders, waiting for you,
  shipped, breaker open, paused) with the owner's markers and automatic
  ones (setting changes, delegations, breaker), the last 24 h (with what
  was spent and the cost per publish), DORA and the
  event log. A marker is added from the chart (name, optional minutes).
  Every Over time chart colours markers by kind (yours purple, setting
  changes yellow, delegations teal, breaker red) with a legend, numbers
  each one on a tag above the charts, lights it up on hover and lists the
  window's markers under the chart (number, time, kind, name).
  Every Over time chart shows its scale (the top and zero values, with
  the unit: builders, items, issues, minutes, %, tokens) and the latest
  value. Hovering a bucket shows the time it covers and its value; a tap
  or click writes the same under the chart's name, and "values" lists
  them all. A bucket with no reading is a gap, not zero. The Gate and Cost
  charts are per hour for windows of two days or less, per UTC day up to
  120 days, else per week from Monday; Machines shows the highest reading
  per 15 minutes (24 h), hour (7 days), six hours (up to 42 days), day (up
  to 170) or week; the Bridge keeps its own buckets. **All time** starts at
  the project's first event (Machines: the PC's first sample) and the page
  says that date; aiq deletes none of these records. A page whose answer
  took long is refreshed by itself after ten times as long, five minutes at
  most. A chart with only one or two buckets lists the values instead of
  drawing a step.
- **Waits on me**: blocked issues that wake the owner (one blocked by red
  gates also offers **Gate it again**, `aiq regate`), holds on a protected
  path, held publishes, open questions on ready issues, agent ideas not yet
  promoted (unless `auto_promote = on`), tooling work waiting for the
  owner's go (**Tooling to approve**: **Build it** or **Drop it**), missed scheduled jobs (a
  retrospective more than 8 days overdue, a job paused at its budget whose
  resume time passed 2 h ago), the canary and start-up alarms, and three
  job transcripts a week to read (marked read from the page; the three are
  picked once per week and kept, so once they are read nothing more comes
  until the next week). Each one opens with a one-line headline in plain
  words (for example "Review sent APP-6-10 back: 4 findings"), then its
  details in labelled parts: what happened, the likely cause and the next
  step for an alarm; a review's findings one per line, each with its kind,
  its file:line (a link that opens the file at that line in VS Code) and
  its text, never cut mid-word. The full original message stays one click
  away under **Full message**. Below that come what changes, why it is the
  owner's, its buttons and the command that does the same. Every item has a button: a held publish can
  be taken out of the queue, a sampled transcript opens in the page, an
  alarm opens the setting it names. A hold on a protected path recommends
  from the change itself, in one line under "aiq's advice": "Land it" when
  it is small (`protected_land_lines`, 20 changed lines at most) and leaves the referee alone
  (aiq's config, the gate and holdout scripts); no recommendation, and
  "read the diff", when it changes the referee or more. "Send it back" is
  never recommended for you. A hold on a protected path is listed only
  while integration's own check (the current authorized tip, its protected
  diff, the allows on record) would still hold it: once allowed it leaves
  the list at once, and the Work page says `allowed past its protected
  path: the next gate takes it` when the change is reviewed and nothing
  else stops it. When aiq cannot check it again (no branch, the branch
  moved, a git error), it stays listed with the reason. The Bridge's
  Goal measures add "Your touches": the owner's actions in the same window
  by cause (allow, answer, send back, gate again, drop, promote, try
  again), each counted once whether it came from the command line or the
  dashboard, and per publish (none when nothing was published). Answers
  and unblocks made in ait itself leave no aiq event and are named as not
  measured. The Bridge's lanes list your delegated issues
  first among the queued ones, and warn while `workers` is above ait's
  `wip.in_progress`.
- **Stat cards** (the Bridge's tiles and each page's cards): a value too
  long for its card (a path, the gate command) shows on one line in
  smaller type, cut with `…`; hovering the card shows its label, full
  value and note.
- **Work**: every open issue in ait's board order (backlog, ready, waiting,
  running, in review; within each, ait's own priority, rank and id), with
  chips (priority, the running job, who holds the claim), what delegating
  it would do, a Delegate button, your queue of delegated issues (each with
  the reason the last tick gave for not starting it yet, and the `--now`
  switch) and recent jobs. A job shows its digest (see `aiq log`), its start-up tokens
  and its latest steps (what the worker said, each tool call, errors),
  refreshed every 4 s while it runs; "Open transcript" shows every step. A
  running build has a Stop button: the worker stops the engine, the issue
  is blocked `stopped by the owner ... wake: owner` (not resumed), and the
  card gives the line to take the session over in your own terminal
  (`cd "<worktree>"; claude --resume <session>`). A headless run takes no
  input, so Stop and take over is how you step in.
- **Measures**: the goal measures week by week (Monday to Sunday, UTC), one
  chart per question: faster (median hours from first build to publish),
  cheaper (new tokens per publish, cache reads not counted, as the weeks
  before aiq were measured; money per publish by your prices, else the
  engine's figure), quality (publishes never sent back before they were
  published; publishes followed by main red or a revert), your time (your
  answers per 10 publishes) and comparable (publishes per week; risk share,
  not measured yet). The weeks before aiq come from the `baseline` setting
  (typed in on the page), markers such as "switch to aiq" are drawn, and a
  week aiq has no record for shows "n/m" (not measured), never a zero.
- **Pages**: Builders (slots, builds, why slots are idle now, where the
  time went for the items published in the window, in item-hours (items
  that overlap each count), each phase split into the time one of the
  item's own build, review or gate runs was running and the other elapsed
  time (waiting for a slot, for you, or for a gate), idle slot hours with
  work ready and with nothing ready, counted only outside pauses and peak
  hours, and their share of the scheduled slot-hours; the old Time page's
  address shows this page), Ship (publish queue, published, refused),
  Gate (gate time over the window: total, minutes per landed issue, the
  share spent on red runs, median; a table per UTC day, quiet days
  included, with runs, cache hits, gate minutes, red minutes, issues
  landed and minutes per landed issue, and charts of the same; **Ships**:
  each green gate that landed, with its issues, how many runs they took,
  their gate minutes and red minutes, and the time from the first run to
  landing; **Issues by gate time**; red gate time by the cause recorded on
  each run; with `test-times.txt`, test time reported and the slowest
  tests with their median, latest and change; flaky tests: failed, then
  green on the same tree; **One gate run** and **Which step got slower**
  (see "Gate steps"); confirmed flaky tests: pairs per test, the
  issues, and the last red and green gate jobs; and the last 50 runs, a cache hit shown as
  `cached`. A batch run's time is shared evenly between its issues, here
  and on Cost; a gate of main alone counts in the totals and is no
  issue's. A ship's runs are each of its issues' runs since that issue
  last landed, looked up to 7 days before the window), Machines (CPU, memory, commit, free disk, worktree size,
  worker processes and tick time from the samples `aiq run` takes each
  minute, and the biggest memory users at the last peak; a red or a time
  limit given to a memory peak names the largest program outside aiq's jobs
  then, on Windows), Agents (per engine, model and job kind: runs, exit 0, tokens,
  money; review reject rate and findings per lens; shown only, aiq does not
  re-route by it), Cost (tokens, new tokens and cache reads, money and money per publish,
  tokens per day in UTC days, costliest jobs, costliest issues
  with their reviews and gate minutes charged to them, prices) and DORA
  (7 and 30 days, and all time when picked, graded Elite to Low; a change failure is a publish
  followed by main red, or a `Revert ...` commit on main). Builders lists
  the builds running now, each with Stop. Ship shows the publish queue with
  a state chip and an X that takes a commit out of the queue (it stays in
  git), and main's commits the remote does not have yet (as of the last
  fetch or push) with "Push all" and "Push up to here", which run
  `aiq push`'s checks.
- **Project settings**: **All settings** lists every config key by group
  (filter box at the top) with its default, the config file's value, the
  dashboard's value (and when it ends) and the value in force. Each row
  saves on its own, "until I reset it" or for 4 hours to 1 week; Reset goes
  back to the file or the default; the counter says how many are changed
  here, and a row of another family key (`engine.codex`,
  `pack.build.APP`) can be added at the bottom. While any value is changed
  on the dashboard, the Bridge shows one line naming each, with its end.
  Above it: clean room, pause/resume, automatic promotion and
  frame when idle as switches, and the workers, peak hours,
  pause-at count, gate, gate timeout, protected paths and goal line as
  fields, each saved on its own, checked first (a bad value is refused
  with why), stored in aiq.db where it wins over the config file, and
  logged; "Reset to file" goes back to the file's value. aiq's own config
  stays protected whatever `protected_paths` says. Every change so far is
  listed. The **aiq version** panel shows the version running (also next
  to the name at the top of every page), its API and schema, and where the
  exe is. "Check for a release" asks GitHub; when one is newer, "Update to
  <tag>" installs it; "Install this file" installs an `aiq.exe` or release
  zip chosen from this PC; "Roll back to <version>" puts the previous exe
  back. Each asks for a second click, works as `aiq update` does, then the
  dashboard restarts itself on the same port and the page reloads.

`GET /api/projects`, `GET /api/machines`, `POST /api/machines/migrate`, `GET /api/<project>/{bridge,waits,work,settings,measures}`,
`GET /api/*/bridge` (every project), `GET /api/<project>/page/<name>`
(`builders`, `time` (shows Builders), `ship`, `gate`, `machines`, `agents`,
`cost`, `dora`), each taking `?range=24h|7d|30d|all`,
`GET /api/<project>/job/<n>`, `GET /api/version`, `GET /api/update/latest`,
`POST /api/update` (`{}` for the latest release, `{"rollback": true}`),
`POST /api/update/upload` (the file as the body, up to 128 MB), `POST /api/<project>/action` with `{"do": ...}`:
`delegate` (`ids`, `now`), `clean_room`, `auto_promote`, `frame_when_idle`
(`on`), `pause` (`reason`), `resume`, `answer` (`id`, `text`: an `answer:`
note as the session `owner`, and ready again if blocked), `refuse` (`id`,
`text`: back to ready with the reason), `allow` (`id`), `promote` (`id`:
planned, or ready if planned with criteria), `drop` (`id`), `fix_link`
(releases aiq claims no job holds, including claims left on blocked
issues by a worker that is gone, sends in-review issues whose branch is
gone back to ready, and lists what is left), `marker` (`text`, `minutes`),
`read` (`id`: a sampled transcript read), `set` (`key`, `value`: one of
`auto_promote`, `frame_when_idle`, `workers`, `peak_hours`, `needs_you_max`,
`goal`, `gate`, `gate_timeout_minutes`, `protected_paths`, `baseline`; an
empty value goes back to the file), `stop` (`id`: a running build's job),
`unqueue` (`id`: a queued commit, or its start), `push` (`id`: a commit on
main to push up to, or empty for all of main). Each action takes its
command's own path and is an event. A POST must carry `X-Aiq: 1` and, if
it has one, a same-origin `Origin`, so another site cannot act (403).
Settings set here (aiq.db) win over the config file.

### The breaker

While the breaker is open no new build starts in the project; reviews,
evidence, integration, publishes and the main-red fix go on. It opens on
main red, on `breaker_failures` failed jobs within `breaker_window`
minutes, on a job that died on a plan usage or rate limit (as above; one whose reset
the engine named holds only until that reset), or on too much ceremony:
more than `ceremony_max` wasted jobs per publish over 24 h, naming the
three issues with the most. A job is wasted when its ticket was refused
again for the same cause after it (for a red gate, the same failing step
and error); a ticket that is reworked once and lands wastes nothing, so a
normal flow of build, review, gate, refine and one rework never opens it.
Jobs aiq or the engine caused never count: one that failed on a usage or
rate limit or within a minute, an evidence job, one a restart or the
owner's Stop interrupted. The reason says what would close it (`it closes
when 1 more ticket publishes, or at 18:40 UTC when job 61 ages out`; for
failures, when they leave the window; for main red, when main is green).
It closes by itself when the cause
clears, or on `aiq resume`, which starts every window afresh. Each opening
and closing is an event and a marker on the charts; the idle row says
`breaker open: ...`. Any cause but main red is also a Waits-on-me item
(close it there, as `aiq resume`).

### `aiq log <job> [--digest | --tail n | --grep text]`

What a job did without reading its log. The digest (default) is kept at
the job's end: how it ended (or its state), tool calls by name, denied
calls, files changed, commits, criteria checked, errors (repeats counted),
the engine's result and the last text. A gate job's digest says green or
red, its log, and for a red the failing step and first error. `--tail n` gives the last lines (at most 200), `--grep text` the
matching lines (at most 50).

### `aiq stats [--since 7d]`, `aiq price [<model> <in> <out> [<cache read> [<cache write>]]]`

`aiq stats` prints the dashboard's numbers as JSON for every project (or
the one `--repo`/`--project`/`--config` names): publishes, refusals and
their causes, jobs, tokens and money (per publish too), redo and escape
rates (an escape is main red or a revert on main), review reject rate, findings per lens, lead time, time to restore
and DORA with grades. `tokens_by_spend` splits the tokens (and tokens per
publish) into `build` (first attempts), `rework` (later attempts),
`verify`, `refine` and `other`; `build_tokens_by_attempt` gives, per
build attempt (`1` is the first build, then `2`, `3`, `"4+"`), `jobs`,
`tokens`, `median`, `resumed` (how many resumed the earlier session) and
`at_ceiling` (how many the token ceiling stopped) and `stuck` (how many
were stopped for changing no file), so you can see whether
rework got cheaper; `cache_read_pct` is the share of tokens
read from the engine's prompt cache (a tenth of the price of fresh input);
`new_tokens` (and `new_tokens_per_publish`) are the rest: fresh input,
cache writes and output, the main session's and its subagents'. `redone`
counts the publishes whose issue was refused at integration before it was
published, and `redo_rate` is its share of publishes: the Bridge's Last
24 h, its goal measures and the Measures page count it the same way.
The text output prints both. A job's tokens include those of the
subagents its engine started (the engine's own result leaves them out). `--since` takes `30m`, `24h` or `7d`. `failures` counts failed builds by cause,
reviews that ended early by cause, and refusals by cause and issue prefix
over the same span (`{"builds": {cause: n}, "reviews": {cause: n},
"refusals": {cause: {prefix: n}}}`), and the text says `failed builds by
cause: ...; reviews that ended early: ...; refusals by cause: ...`. Every
job of any kind that does not end well keeps its cause (`fail_cause`) and
reason (`fail_why`), the first ones given; the causes are `timeout`,
`stalled`, `repeat-call`, `ceiling` (its token limit), `stuck`
(it read on and changed no file), `no-commit`,
`unproven`, `no-progress`, `precheck` (its pre-queue check fails),
`unread` (a review left files unread), `no-verdict`, `released` (the
worker no longer held its issue), `red` (a gate), `refused` (aiq did not
take what the job produced), `budget`, `limit`, `account` (the engine refused it), `machine` (worker gone, aiq's own error, a checkout
that failed, out of memory), `owner-stop`, `superseded` (a review whose issue was submitted
again) and `other`. A retro's digest
lists failed builds by cause, the other jobs that ended early by cause,
and refusals by cause and issue prefix. `gates` holds the last 10 gates (`at_ms`, `result`, `seconds`,
`waited_ms`, `memory_mb`), `memory_mb_max`, and the slowest tests' spread
over their last five runs (`last5_min`, `last5_max`). `gate_steps` holds the
steps' times (see "Gate steps"), always over the last 14 days.

`landed_issues` says how the landed issues went, over those aiq built
itself (`built`; `live` counts those a live session submitted):

- `first_try`: percent right the first time: one build, no failed review
  and no refusal before it landed. A build ended by aiq, the machine, the
  account or a usage limit is not a try of the work.
- `without_you`: percent that landed with no `allow`, answer, approve,
  gate again, retry or other word from you.
- `lead_ms` (first build to main), `tokens` and `money` per issue, each
  with its `median` and `p95`: 95% of the issues took no more. A `p95`
  needs 20 issues. Issues whose cost is not fully known are left out of
  `money` and counted in `left_out`.
- `lost`: the jobs, tokens and money of jobs ended by a fault that is not
  the work's; `cause_not_recorded` counts older jobs that ended badly
  before aiq kept a cause.

### Gate steps

A gate that prints `start <step>` as a step begins and `ok <step> (m:ss)` or
`FAIL <step> (m:ss, ...)` as it ends has its steps timed. aiq reads the
gate's output while it runs and notes when each line arrived, on this PC or
on the agent that runs the gate. Only the first gate command's output is
read, up to the first `=== <step>: FAIL` block; a rerun, the evidence check
and the holdout are not steps. Fewer than two finished steps record nothing,
and nothing here changes a verdict or who is charged.

- The `gate` event keeps `steps` (in the order they finished: `name`,
  `start` and `seconds` in seconds, `ok`, `after`: the step that had ended
  last when it started), `steps_open` (started, never ended: cut short),
  `steps_placed` (where the starts come from: `measured`, when every line
  arrived within 3 seconds or 3% of the gate's time of what the step
  printed; else `order`, each step from the end of the one it came after;
  `none` when a step is named twice, over 60 steps are named, or a step
  prints no time), `steps_exact` (true when `measured`) and `gate_seconds`
  (the gate command alone, without a rerun or holdout).
- **One gate run** on the Gate page shows any of the last 20 runs with
  steps, as a flow and as a timeline, with the last step to finish and what
  ended before it marked. An arrow means "started after that one ended":
  it needed it, or waited for a free slot. Every run is
  drawn, unless its steps are placed `none`: those are listed. A run placed
  by `order` says so. A run with a step cut short has no last step.
- Gates of the last 14 days from before aiq timed steps are read once from
  their `gate.log`, placed by `order`, and kept; no new log is
  begun after 2 seconds of a page load or `aiq stats`. Gates with a rerun,
  and gates whose log is gone, stay without steps.
- **Which step got slower** compares each step's median in the last 5 gates
  with the 7 days before them (at least 7 gates). It is marked slower at 2
  minutes and 25% more, when it also grew 25% more than the other steps did
  (a busy PC slows them all). The last 5 gates are the same ones for every
  step, and a step needs a time in at least 3 of them. `first` is the first gate at the new level:
  where it was first seen, not who caused it. Only green gates of every
  test, with steps not placed `none`, no step cut short, no rerun, and on the PC of the
  newest such gate, are compared.
- **What the gate cost per day** adds the minutes gates waited for memory to
  their passed and red minutes, per issue landed.

A Codex engine is counted too when its command prints JSON lines
(`codex exec --json`): its tokens, with Codex's cached input as cache
reads, are recorded once each turn ends, so a run stopped mid-turn has no
count. Give it a model to price, for example `tier.deep = codex:gpt-5.5`,
`verify.codex = codex exec --json --model {model} --sandbox workspace-write
--add-dir <AIQ_HOME>\logs --skip-git-repo-check -` (the brief comes on
stdin; the extra folder lets it write its verdict) and `aiq price gpt-5.5
<in> <out> <cache read>`. Codex reports no cost of its own, so without a
price its money is unknown; `unpriced_jobs` in the numbers says how many
jobs that leaves out. Codex's output never names its model, so aiq reads
it from Codex's own session file for the job's thread (under
`CODEX_HOME`, by default `.codex` in your home folder): a command without
`--model`, which runs Codex's own default model, is priced by the model
that really ran, for example `aiq price gpt-5.5 ...`. Only when that file
is not found is the job priced by the tier's word (`tier.deep =
codex:default` takes `aiq price default ...`); a job whose model is known
but has no price stays unpriced, so a price for `default` never keeps
charging an old rate after Codex changes its default.

`aiq price` sets what a model costs per million tokens (cache read
defaults to a tenth of input, cache write to 1.25 times input) and lists
the prices. A price applies to every model whose name contains it; when
several do, the longest name counts (`opus-5` before `opus`). A job no price
matches is counted at the cost its engine reported for that run (claude's
`total_cost_usd`, in US dollars, is the running total of its session, so a
resumed session's earlier runs are taken off). When some of a cost is not
known (a subagent's model has no price, or a run was stopped after its
engine's last figure), money shows as "at least" what is known, and as
"unknown" when nothing is: never as zero, and never as a whole cost.
`money_complete` says which, `unpriced_jobs` how many jobs leave it open,
and `money_sources` how many jobs were counted by your `prices` and how
many by the `engine`'s figure. A price covers the subagents' tokens too (at the job's
model); a job recorded before aiq kept its subagents' split falls back to
the engine's figure. `aiq run` reads that split from older jobs' logs, a
few each tick; a job whose log is gone counts all its subagents' tokens as
new tokens. The dashboard's Last 24 h panel shows what was spent and the cost
per publish, and a job's card shows its cost and its subagents' input
tokens.

### Trials: `aiq trial`, `aiq replay --policy <name> [--since 30d]`

Changing `impact`, `impact_trial`, `decisions`, `policy`, `lead_trial` or `lead_when` is a `setting`
event at the next tick: a marker on the charts, so before and after can be
compared. `aiq trial` shows, per impact arm, the reviews, how many asked
for changes and how many reviewed issues were refused at integration all
the same; and, once a decisions file is set, the planners' questions to
the owner per week before and after.

`aiq trial lead` reports the delegation pilot (`lead_trial`) per arm,
counted from each issue's enrolment so that issues which never landed stay
in their arm: enrolled, landed and open issues; the spend on every job of
the issue and of its reviews, per landed issue, with a 90% interval from
resampling whole issues; jobs whose money is unknown (never counted as
nothing); issues landed without the owner and owner actions per landed
issue; review refusals and red gates per issue; ceiling stops, subagent
cut-offs and recoveries; subagents started and jobs over
`lead_max_delegations`; and the median hours from enrolment to main. Until
each arm has 20 issues the verdict reads `pilot: feasibility only`; after,
`lead arm cheaper` or `dearer per landed issue` only when the two
intervals do not overlap, else `inconclusive`. While either arm has a job
of unknown cost (a model with no `aiq price`, a subagent's included), its
spend is short, so the verdict reads `inconclusive: incomplete costs` with
the count per arm (the pilot line names it too), `spend_complete` is
`false`, and the text shows that arm's spend as `at least`. A build in the lead arm
gets the brief section `## Delegating`; one resuming after its subagent
was cut off gets neither the tool nor the section, and keeps its arm.
Each build job records `lead` (`arm`, `reason`, `phase`, `enrolled_at`,
`offered`, `recovering`, `max_delegations`), and every claude job's
`engine_result.run` records the subagents it started (`delegations`),
their models (`child_models`), its largest main request (`peak_context`)
and the engine's version. Subagents that name their model are priced by
their own model; one with no price leaves the job's money unknown.

Every build start records the issue picked and the ready issues it was
picked from. `aiq replay --policy <name>` replays those picks under
another dispatch order: how often it would have picked another issue, and
how the issues each would have picked fared (published, median hours from
first build to publish, refused). Nothing changes until the owner sets
`policy`. The code-graph trial (design §16, item 12) runs only if the
impact list shows a gain, so it is not built.

### `aiq marker add <name> [--minutes n]`, `aiq marker list`

A marker on the dashboard's charts (a new prompt, a model change), with an
optional span. `aiq run` also samples the machine (CPU, memory, free disk,
worker processes, tick time) and each project (builds, waiting, ready,
paused, breaker) once a minute for the charts and the Machines page, on a
thread of its own. The Machines page also lists slow ticks (10 s or more,
slowest first) with the five steps that took most of their time. A sample takes at most about 30 seconds: the machine
first (CPU, memory, commit and free disk, from one OS call of at most
20 s; when memory in use is 90% or more, at most once per 10 minutes, also
the 15 process names using the most memory, grouped by name, with no
command lines), then aiq.db, then ait (each call at most 20 s and never past the 30 seconds).
A stage that would start later is skipped and listed in the sample's
`skipped`; each sample records how long its stages took (`took_ms`) and a
stage's error (`error`). A sample's rows are written together. A sample
that fails is said on `aiq run`'s stderr, at most once per 15 minutes.

Every ait call aiq makes has a time limit: 120 seconds for routine calls
(claims, notes, state changes, show, list, next), none for maintenance
(`ait backup`, `ait check`, and a list of every issue with `--all`). A
call that runs past its limit is stopped and fails with `AIT_TIMEOUT`
(retryable); what it was asked may or may not have happened.

**A tracker that does not answer is backed off.** After a routine ait
call of a project times out, aiq does not ask that project's ait again
for 10 minutes, then 20, 40 and so on up to 2 hours while it keeps timing
out (calls that time out together count once). Meanwhile both halves of
the project's pass are skipped at once, any ait call aiq would make for
it fails with `AIT_BACKOFF` without starting ait, `aiq tick` answers
`AIT_BACKOFF` (`<project>'s tracker is not answering (N ait timeout(s) in
a row); aiq asks it again in M min`), and Waits on me shows only a
`Tracker not answering` item, read from aiq's own record. The first
routine call that answers after the wait clears it. Other projects go on
as usual.

**One list per scheduling pass.** Within one scheduling pass of a
project, every plain `ait list` (by state, type, prefix, claimed, stale,
`--all`, `--limit`) is answered from one `ait list --all` made for that
pass (a 120-second limit), filtered the way ait filters it. Nothing is
kept after the pass, and any write aiq makes during it makes the next list
ask ait again. `next`, `show` and every write still go to ait each time.
A project with `workers = 0` and no job of aiq's open is swept (claims,
stale claims, leftover folders) once every 30 minutes instead of on
every tick, and, when no agent PC serves it either, scheduled only then;
its other scheduling passes ask ait nothing. Each ait launch at a memory peak could stall up to its limit; a
tick that made a dozen of them took up to 9 minutes and held the other
project on the dispatch lock (`BUSY`).

A review's verdict is
recorded as collected only after the tracker took it: a failed or
stopped tracker call leaves it to be collected again on the next tick,
which picks up where the tracker stands.

## Several PCs

One PC is the **host**: it keeps the only aiq.db, runs `aiq run` and
`aiq serve --lan`, and owns main and the queue. Other PCs are **agents**:
they run builds, reviews and gates the host hands them, and send the
results back. Nothing is shared but the HTTPS link (TLS 1.3, the host's
certificate pinned by its fingerprint, a device token from
`aiq remote add`); commits travel as git bundles over it, each holding only
what the other side lacks. ait is reached by each PC on its own (the agent's
ait in remote mode, pointed at the host's).

### `aiq agent --host <addr:port> --token <t> --fingerprint <sha256:...> [--slots n] [--lan-port n] [--check]`

Run on the agent PC. It first checks the PC and the link: the host answers
and the token is accepted, git is 2.38 or newer, aiq's version (a note
when it differs from the host's), `claude` is signed in, and, for every
project the host serves, a clone registered under the same name
(`aiq project add <path> --name <n>`), its ait answering, and the programs
its config names (the first word of the `engine.*`, `gate`, `holdout` and
`evidence_check` commands, plus `agent_needs`) found on PATH. Each failed
check says what to do. `--check` prints the list and stops: exit 0 when at
least one project can run here, else `CHECK_FAILED` (exit 7). The checks
are also sent to the host, which shows them on the Machines panel.

Without `--check` it then runs until stopped: it asks the host for work
every 2 s, runs up to `--slots` (default 2, 1-64) tasks at once, each in
its own worktree of the local clone, and keeps checking in. A project
whose checks failed gets no work. `--lan-port` (default 7421) is the port
it serves on if it ever becomes the host.

**How a job moves.** When a project's local slots (`workers`, and the
machine cap) are full, the host puts the next job on the online agent with
the most free slots. The host still starts its usual `aiq worker` for it,
which hands the job to the agent as a task and waits: the agent fetches the
commit, runs the same worker with the same brief, time limit and budget
(paths are mapped to its own folders), and uploads the result files and a
bundle of the commits it made. The host puts those commits on the job's
branch, so review, integration and the dashboard see a job like any other.
A Stop on the dashboard reaches the agent on its next check-in. An agent
that stops checking in for 90 s is lost: its running jobs end as failed,
saying the agent stopped answering, and are handled like any failed job.

**Gates.** With `gate_machines` (see Config), a gate's steps (evidence
check, gate, holdout) may run on an agent. The gate's lock, its
`gate_resources` and its cache stay on the host, so two gates never share a
resource whichever PC runs them. A gate that loses its agent is
interrupted and gated again.

### `aiq machines [forget <name>]`

The host and its agents: role, online (seen in the last 30 s), busy and
free slots, version, and the checks that failed. `forget` removes an agent
that is gone. The dashboard's Bridge shows the same panel.

### `aiq migrate --to <agent> | --cancel`

Hands the host role to an agent. Refused when the agent is offline, has no
certificate of its own (run `tools\make-cert.ps1` on it) or lacks a
project. Then:

1. **Draining**: no new job, build or integration starts; running ones
   finish.
2. **Ready**: aiq.db is copied (`VACUUM INTO`) and the agent is told.
3. The agent takes every branch, main's tip, the copy of aiq.db and the
   device tokens (keeping its own files as `*.before-host-<time>`), tells
   the host it is done, and starts serving (`--lan-port`) and running the
   queue.
4. The old host's `aiq run` stops and joins the new host as an agent with
   a fresh token, so it keeps building.

`--cancel` stops a handover that is not done. Alone, `aiq migrate` gives
the state. The dashboard's Machines panel has the same buttons ("Migrate
host to this agent", "Cancel handover"). Job logs stay on the PC that ran
them.

## Data safety and restarts

### Restarts

A restart loses at most one gate:

- **A gate's result expires when the gate changes.** It counts only under
  the `gate`, `evidence_check`, `holdout` and `recheck` commands it was
  earned under, and the content of every file outside the repository they
  name (files over 1 MB, which are programs, count by size and date).
  Otherwise the tree is gated again, and a merge already in the publish
  queue is `dropped` (`cause` `gate-changed`, event `publish`
  `gate-changed`) and gated again, charged to nobody. What you put in the
  queue with `aiq land` needs no gate and stays. Files that change while a
  gate runs make that result count for nothing once; a file that changes in
  two gates in a row, the gate writes itself, and it is no reason. A named file that cannot
  be read stops the pass with an error that names it. A green from an agent
  PC is published but not used again when the commands name outside files,
  since that PC has its own. The first gate of each waiting tree after an
  update of aiq that changes this list runs once more.
- `gate_fingerprint` covers what no command names (a compiler, a database's
  schema): it runs in your checkout, for at most 30 seconds and 4 KB, after
  a green gate and before that green is used again. Another answer, or none
  (no output is none), runs the gate again. It never stops a fresh green from landing.
- A green that is used again has its `evidence_check` run again first.
- Each gate result is cached in aiq.db by tree. A tree gated green (with every
  cited test passed) is never gated again: killed after a green gate, the
  next tick publishes without one. A red result is charged to the issue once
  (`charged`), even if aiq died before writing the refusal.
- A gate job a dead aiq left `running` becomes `interrupted`; its gate
  process is stopped only when it is proven to be that job's (see "One
  engine per checkout").
- Killed after the publish, the next tick finds the `Issue-ID` merge on main
  and only closes the issue and cleans up.


## For developers (agents)

The rules for changing aiq are in [AGENTS.md](../AGENTS.md). Every commit
passes the quality gate, which CI also runs on Windows and Linux:

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

**How the tests work.** The scenarios in `tests/scenarios/` run the real `aiq`
binary against a temporary git repository under `target/`, with a real ait
tracker, and assert on its JSON answer, exit code and the resulting git
state. They need an ait binary in `AIT_EXE`. `.\build.ps1 -Gate` (and
`tools/aiq/gate.ps1`) set it to the sibling `..\issue-tracker\target\release\ait.exe`
when it is unset. CI downloads the ait release pinned in
`tools/aiq/ait-version` (a release tag of cryptton2004/ait, such as
`v0.3.5`): the Windows or Linux zip of that release, checked against its
sha256 file. To move to a newer ait, put its release tag in that file in
the same pull request as any change that needs it; an ait change that is
not released yet has to be released first.
The helpers the scenarios run are in `examples/`: `testgate.rs` is a
scripted gate (controlled by a `gate.ctl` file) and `testengine.rs` a
scripted worker engine. `tests/scenarios/common/mod.rs` holds the shared set-up.
All scenarios are one test binary, so they run in parallel. Each one
records its time in `target/tmp/scenario-times.txt`; where
`AIQ_SCENARIO_BUDGET` is set (Linux CI sets it to 1), a scenario that runs
over its budget (45 s times that value) fails and says to split it.

| File | What it holds |
|---|---|
| `src/main.rs` | the command line: commands, help, `version` |
| `src/args.rs` | the argument parser |
| `src/error.rs` | error codes, exit codes and the error JSON |
| `src/output.rs` | a command's JSON answer and its short text |
| `src/config.rs` | the repository aiq serves and its config file |
| `src/home.rs` | `AIQ_HOME` and the project registry |
| `src/db.rs` | aiq.db: migrations, jobs, key-values |
| `src/events.rs` | the append-only event log |
| `src/proc.rs` | running configured commands (ait, the gate, checks) |
| `src/proc/drops.rs` | `worker_env_drop`: what a job's processes do not inherit |
| `src/git.rs` | git through its command line |
| `src/glob.rs` | path globs for `protected_paths` |
| `src/ait.rs` | ait through its command line, and the dashboard's cache of its answers |
| `src/overview.rs` | one picture of the tracker (`ait overview`, or older calls) |
| `src/install.rs` | `aiq install` |
| `src/project.rs` | `aiq project`, `aiq workers` and the machine's worker slots |
| `src/share.rs` | sharing one PC's slots and gate resources between projects |
| `src/publish.rs` | publishing to main (the overlap rule) |
| `src/queue.rs` | the publish queue in `refs/aiq/queue/` |
| `src/status.rs` | `aiq status` |
| `src/tick.rs` | `aiq tick` and `aiq run` |
| `src/integrate.rs` | integrating reviewed issues |
| `src/batch.rs` | landing several issues in one gate |
| `src/batch/culprit.rs` | the member a red batch's failure points at |
| `src/batch/settle.rs` | whether reruns alone prove that member is to blame |
| `src/batch/solo.rs` | what a red of one member alone means: main, the machine, a flake, or a charge |
| `src/batch/fresh.rs` | what a pass reads again between its gates, and who is gated alone |
| `src/gate.rs` | the candidate an integration gates, and the gate run |
| `src/jobs.rs` | gate jobs, the tree-keyed gate cache, recovery after a crash |
| `src/reconcile.rs` | what git already says about an issue |
| `src/proof.rs` | the rules an integration reads from ait (pure functions) |
| `src/mainred.rs` | main red: the bug aiq files, and waiting for its fix |
| `src/mainred/known.rs` | what is known about single tests on main, and the open bug that names one |
| `src/mainred/probe.rs` | gating main itself, and what its answers prove |
| `src/canary.rs` | the gate canary |
| `src/dispatch.rs` | building ready issues with workers |
| `src/launch.rs` | starting one build job, adding its review |
| `src/lenses.rs` | the project's rules and facts in each review brief (`review_rules`, `review_facts`) |
| `src/rework.rs` | rework: resume or fresh, build tokens per attempt |
| `src/worker.rs` | `aiq worker`: the process around one headless model job |
| `src/meter.rs` | what the watchdog reads from the engine's log: tokens, running tool calls, loops |
| `src/meter/limits.rs` | the two token limits of a build: stuck, and the fixed ceiling |
| `src/stuck.rs` | telling a stuck build so once, in its own session |
| `src/submission.rs` | which submission each review judged, dropping older ones, and checking a queued merge again |
| `src/claimed.rs` | a handoff or note that a `review:` proof names, shown to the reviewer as a claim |
| `src/stack.rs` | branches built on another unlanded issue: finding what they carry, their order, their waits |
| `src/own.rs` | what a branch itself changes on main, also after it merged main and a sibling |
| `src/faults.rs` | workers lost to aiq's or the machine's faults: the second look, the cap, parking, which sessions may be resumed |
| `src/brief.rs` | the brief a build worker reads |
| `src/prompts.rs` | `aiq lint-prompts`, `aiq boot-cost`, `aiq prohibitions` |
| `src/review.rs` | blind review jobs, and the refutation brief |
| `src/overtime.rs` | a build stopped at its time limit: one short continuation if it committed |
| `src/jobs/end.rs` | the one place a job gets its final state, and its cause when it did not end well |
| `src/listkeys/kept.rs` | the test names that stand in while `test_keys` fails |
| `src/proof/split.rs` | how evidence text is cut into keys |
| `src/stops.rs` | how many times an issue's builds were stopped since it last moved on, in all and by cause |
| `src/recount.rs` | older jobs' tokens counted again from their logs |
| `src/gatemem.rs` | memory headroom for gates, and the build limit while one runs |
| `src/topmem.rs` | the biggest memory users at a peak, and the largest one that is not aiq's |
| `src/recheck.rs` | running a red gate's failing tests again on its rework (`recheck`) |
| `src/repeat.rs` | when a red gate is the same failure again, and what the owner reads |
| `src/review/verdict.rs` | reading a reviewer's verdict file and a refutation, and whether a fail is concrete |
| `src/review/read.rs` | the proof that a reviewer read every file its brief did not show |
| `src/review/collect.rs` | collecting review jobs: acting on a verdict, supplying unread files, a lost reviewer |
| `src/review_history.rs` | what a re-review is told about earlier rounds |
| `src/evidence.rs` | evidence jobs |
| `src/frame.rs` | frame (planning) jobs |
| `src/refine.rs` | the refinery for small conflicts |
| `src/refine/checked.rs` | what a refine job leaves: its merge committed, checked, sent back or handed to the gate |
| `src/refine/broken.rs` | when a refine job's `BROKEN:` line counts |
| `src/regate.rs` | `aiq regate`: gate a falsely red issue again, no rebuild |
| `src/retro.rs` | the retrospective |
| `src/repairs.rs` | verified-repair memory |
| `src/guard.rs` | agents do not authorize their own work |
| `src/interactive.rs` | `aiq start`, `submit`, `release` |
| `src/referee.rs` | the commands and outside files a gate result was earned under, and `gate_fingerprint` |
| `src/lease.rs` | what runs in a checkout, and stopping what a lost aiq left there |
| `src/leftovers.rs` | worktrees nothing will come back for: removed each tick, or kept and named |
| `src/points.rs`, `src/points/gaps.rs` | review remarks by kind: put to the owner, held against the parent, or stored |
| `src/delegate.rs` | `aiq delegate` and its queue |
| `src/waits.rs` | a worker's `wait:` on another issue |
| `src/slots.rs` | starting jobs in free worker slots: reviews, delegations, builds, then planning |
| `src/owner_only.rs` | which commands a job may run |
| `src/protected.rs` | protected paths: the files the referee's commands name, the check, `aiq allow` by content, whether a hold still stands, the advice in Waits on me |
| `src/touches.rs` | the owner's touches by cause, for the Bridge |
| `src/features.rs` | the API version and the features `aiq version` lists |
| `src/peak.rs` | `aiq pause`, `aiq resume`, peak hours |
| `src/breaker.rs` | the breaker |
| `src/health.rs` | project commands that keep failing: paused, and shown to the owner |
| `src/recheck/tally.rs` | how the pre-queue checks went, for `aiq stats` |
| `src/holds.rs` | why no job or build may start (shared by dispatch and status); the plan usage limit |
| `src/diagnose.rs` | a red gate's failing step and the lines that explain it |
| `src/redgate.rs` | whose fault a red gate was |
| `src/flaky.rs` | confirmed flakes (a red that passed its retry on the same commit) and the possibly-flaky notice |
| `src/flaky/bug.rs` | the one bug for a flaky test that keeps turning gates red |
| `src/redwords.rs` | the words in a red gate's output that mean the machine failed |
| `src/timeout.rs` | a gate stopped at its time limit: one retry, then charged |
| `src/tooling.rs` | tooling work waits for the owner's go: the match, `aiq approve`, the brief paragraph, `aiq:` lines |
| `src/stalls.rs` | the stall checks and why slots are idle |
| `src/digest.rs` | `aiq log`: a job's digest, and the subagents an engine's exit cut off |
| `src/lean.rs` | lean worker commands: no MCP servers, a short tool list, no subagents, the role's skills |
| `src/skills/plugins.rs` | where Claude Code keeps a plugin on this PC |
| `src/skills/missing.rs` | skills a kind names that this PC lacks |
| `src/skills.rs` | role skills: each kind's skills copied into its pack, its settings file, its brief section |
| `src/measures.rs` | the numbers behind the dashboard and `aiq stats` |
| `src/landed_measures.rs` | how the landed issues went: right the first time, without the owner, 95th percentiles, what faults cost |
| `src/money.rs` | what is known about money, whether that is all, and who said so |
| `src/usage.rs` | the token counts of an engine's lines, each request counted once |
| `src/stats.rs` | `aiq stats` |
| `src/failcause.rs` | one cause per failed build, and the failure tallies |
| `src/telemetry.rs` | samples, `aiq price`, markers |
| `src/trials.rs` | `aiq trial` and the trial settings |
| `src/lead.rs` | the delegation pilot: enrolment, the arm split, the lead arm's tools and brief section, a run's shape |
| `src/lead_report.rs` | `aiq trial lead` |
| `src/policy.rs` | dispatch orders and `aiq replay` |
| `src/serve.rs` | `aiq serve`: the HTTP server and its routes |
| `src/lan.rs` | `aiq serve --lan`: the HTTPS listener, sign-in and address ranges |
| `src/remote.rs` | `aiq remote`: device tokens |
| `src/tls.rs` | TLS setup (rustls), the pinned certificate check and random tokens |
| `src/client.rs` | an agent's HTTPS calls to the host |
| `src/machines.rs` | the host's list of agents and tasks, and where a job or gate runs |
| `src/account.rs`, `src/account/back.rs` | the hold while an engine refuses the account: which jobs count, who may run as the test; putting the others back |
| `src/agent.rs` | `aiq agent`: the checks and the loop that takes tasks |
| `src/agent_run.rs` | running one task (a job or gate steps) on an agent |
| `src/agent_host.rs` | the host's `/agent/` routes |
| `src/relay.rs` | the host's side of a job or gate an agent runs |
| `src/sync.rs` | commits between PCs as git bundles |
| `src/migrate.rs` | `aiq migrate`: handing the host role to an agent |
| `src/views.rs` | the Bridge and job views |
| `src/views_charts.rs` | the Bridge's charts |
| `src/views_pages.rs` | the dashboard's detail pages |
| `src/views_gate.rs` | the Gate page |
| `src/gate_times.rs` | gate time per day, ship, issue and test |
| `src/gate_steps.rs` | timing a gate's steps from its output while it runs |
| `src/gate_past.rs` | the steps of gates from before aiq timed them, read once from their logs |
| `src/gate_trend.rs` | the runs the Gate page draws, and which step got slower |
| `src/views_waits.rs` | Waits on me: the owner's decisions |
| `src/limits.rs` | usage and rate limits: spotting them, pausing and holding workers |
| `src/boot.rs` | the start-up cost alarm and judging it again |
| `src/waits_text.rs` | how a Waits on me item reads: headline, details, findings |
| `src/views_work.rs` | Work, Project settings, and the page's actions |
| `src/controls.rs` | the page's settings (and their end times), Stop, the queue's X and push |
| `src/settings.rs` | every config key: group, kind, default, help, who may change it |
| `src/settings_view.rs` | the All settings rows and the Bridge's changed-settings list |
| `src/weekly.rs` | the Measures page: goal measures week by week |
| `src/dashboard.html` | the dashboard page itself |
| `src/dashboard_charts.js` | the dashboard's Over time charts and their markers |
| `src/dashboard_settings.js` | the dashboard's All settings panel and the Bridge's changed-settings line |
| `src/dashboard_gate.js` | the Gate page's one run, slower steps and cost per day |
| `src/dashboard_machines.js` | the dashboard's Machines panel and handover buttons |
