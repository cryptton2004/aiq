# aiq API contract — version 1

This is the stable contract for programs that drive `aiq`: agents and
scripts using the CLI with `--json`, and pages using the local HTTP API of
`aiq serve`. Everything written here is asserted by the integration tests in
`tests/`. Anything not written here is internal and may change at any time.
That covers text output, the dashboard's HTML, aiq.db's tables, and any
field of an answer that is not listed below.

- Contract version: **1** (`aiq version --json` → `"api": 1`)
- aiq.db schema it was written against: the `schema` number `aiq version`
  reports (every change since is additive)

## 1. Versioning rules

Within API version 1, aiq only makes **additive** changes:

- new commands, endpoints, options, fields in an object, error codes and
  row states;
- longer or reworded `message` and `reason` texts.

Clients must therefore ignore fields they do not know, and handle an unknown
error `code` by its exit code or HTTP status. An unknown row `state` means
"not finished, look again later". Any other change raises the version to 2,
gets a note in this file, and the old behaviour stays documented until it is
removed. That includes removing or renaming a field, changing a field's type
or meaning, and changing an exit code.

Check compatibility at start-up with `aiq version --json`:

```json
{"version": "0.1.0", "schema": 9, "api": 1,
 "features": ["serve", "dashboard-controls", "workers", "delegate", "trials", "replay", "fair-share", "update", "regate", "readable-waits", "gate-diagnosis", "usage-limit-hold", "lan", "project-ait", "machines", "delegate-queue", "frame-when-idle", "issue-waits", "content-allow", "red-triage", "review-lenses", "gate-beside-scheduling", "hung-gate", "aiq-errors", "review-lane-hold", "project-remove", "review-read-check", "recheck", "all-settings", "gate-times", "capacity-shown", "broken-merge-proof", "unproven-main", "refusal-in-brief", "review-wait-reason", "flaky-bug", "console-colours"]}
```

`features` names optional abilities, so a client uses one only when it is
listed:

| Feature | What it means |
|---|---|
| `serve` | `aiq serve` and the HTTP API in section 5 |
| `lan` | `aiq serve --lan` and `aiq remote` (section 5, "From another device") |
| `dashboard-controls` | the dashboard's settings, Stop, queue and push controls, and `/api/<p>/measures` |
| `workers` | headless workers (`aiq workers`, build jobs in `tick` rows) |
| `delegate` | `aiq delegate` and `aiq start/submit/release` for interactive sessions |
| `trials` | `aiq trial` |
| `replay` | `aiq replay --policy` |
| `fair-share` | several projects sharing one machine's worker slots (`aiq project add --weight`) |
| `update` | `aiq update` and the update routes in section 5 |
| `regate` | `aiq regate <ID>` and the dashboard action `regate` |
| `gate-diagnosis` | a red gate's rows, events and `aiq log` name the failing step and its first errors; a red that is the machine's or a known flake is not charged (cause `gate-environment`) |
| `project-ait` | `aiq project add --ait <program>\|off` links a project to its ait; `project add` and `project list` answer `ait` and `ait_from` |
| `machines` | `aiq agent`, `aiq machines`, `aiq migrate`, `/api/machines` and the `/agent/` routes (section 5, "Other PCs") |
| `usage-limit-hold` | no job starts while the engine's plan usage limit holds; a job that died on it is `paused` until the reset |
| `lean-workers` | claude worker commands get no MCP servers, a short tool list and no subagents (`subagents = on` keeps them); a build its exit cut a subagent short is resumed |
| `role-skills` | each kind of claude worker loads only the skills `skills.<kind>` names, from its pack; event `skills missing` |
| `engine-costs` | money falls back to the cost the engine reported; Bridge `last24.money` and a job's `cost_usd` |
| `delegate-queue` | `aiq delegate` queues ids (`queue` in its answer, in `/work` and as `kind: "delegated"` rows in `bridge_ait`'s `queued`); nothing is claimed until a worker starts the job |
| `frame-when-idle` | `frame_when_idle` (default on): a worker slot left free after building plans from `ait next --frame` |
| `issue-waits` | a worker's `wait: <ID>` note parks its issue until `<ID>` is done (row `waiting`), then its builder resumes |
| `content-allow` | `aiq allow` approves the protected change itself, not the tip; the Protected path item has `advice` and recommends from the change |
| `all-settings` | every config key on `/settings` (`all`), timed dashboard values (`set` with `for_hours`), `settings_changed` on the Bridge |
| `publish-record` | every outcome after a green gate is one event (`integrate waiting`/`error`/`parked`, `publish queued` with `verdict`, `publish published` with `merge`, `batch`, `by`); `publish_retries`, `aiq unpark` and the `unpark` action; `AIQ_HOME/logs/run.log` |
| `gate-times` | the `gate` event's `holdout_seconds`, `tests_timed`, `test_seconds` and `slowest` (from the gate's optional `test-times.txt`); the Gate page's per-day, Ships, Issues by gate time, red cause and Slowest tests tables |
| `red-triage` | gate classes `others` (the tracker check failed on other issues only) and `suspect` (tests that pass on main, untouched by the change), and the `flaky` notice (gone since `flake-pairs`) |
| `first-build-ceiling` | the token ceiling on every build job, local or on an agent (`ceiling`, `ceiling_why` in job data), the `first_build_ceiling` key (both the key and `ceiling_why` are gone, see `build-token-limits`), tokens recorded for a job the watchdog stopped |
| `leftover-sweep` | each tick removes leftover worktrees that hold no work and gives up stale claims of aiq's worker sessions; `status` `cleanup`; `aiq release --as` on a stale claim |
| `flake-pairs` | the `flake` `confirmed` event and the Gate page's `Confirmed flaky tests` table; no `flaky` item under `needs_you` |
| `tooling-approval` | `tooling_label`; tooling work is skipped (`tooling work waits for the owner's go ...`) until `aiq approve <ID>`, the `approve` action or a delegation (`owner` `approved` event; a `tooling` `waiting` event when first passed by); the Waits on me kind `Tooling to approve`; planning and retro jobs' `aiq:` lines as points with `kind: "aiq"`, the `point_noted` action and `points.noted` |
| `approve-starts` | `aiq approve <ID>` alone lets an issue the approvals file does not cover be built or planned; `then`, `waits_for` and `text` in its answer and the `approve` action's |
| `gate-flaky-file` | the gate's optional `flaky-tests.txt`; the `gate` event's `gate_flaky`; the Gate page's "Passed on the gate's own retry" table (reporting only) |
| `codex-session-model` | a Codex job's `engine_result.model` is the model Codex's session file names; money, the job page's `model` and the Agents page group by it, falling back to the job's `model` when unknown |
| `tick-steps` | a tick half of `aiq run` that took 10 s or more writes its row to `run.log` with `ms` and `took_ms` (its steps and `spawn:<program>` waits: the 15 longest); each sample has `tick_steps` (`project`, `half`, `ms`, `took_ms`) for the slowest half since the last sample |
| `local-host-check` | the 127.0.0.1 dashboard answers `421` unless the request has exactly one Host header, `127.0.0.1`, `localhost` or `[::1]` (with no port or its own) |
| `test-keys-once` | aiq.db schema 4: each test key is stored once per project (`test_keys`); a gate keeps ids into it; `aiq run` converts older gate rows 10 a minute |
| `gate-commit-floor` | config key `gate_commit_floor_mb` (default 2048) replaces the fixed 2 GB of free commit in gate admission, the build hold and peak reds |
| `machine-probe` | on Windows aiq reads the machine itself: the process list, memory, commit, CPU, free disk and the UTC offset (no `tasklist`, no PowerShell) |
| `environment-hold` | a red that fails the same way as a recent red of a different issue (the same test, or with no failed test the same step and error text on the same main) gates main afresh (event `gate` `green`/`red` on main's tree, never `cached`); main red on a tree that passed before holds every gate (rows `waiting`, reason starts `the gate's environment is broken`), events `integrate` `env-broken` / `env-ok`, one standing `gate` alarm; a red with no failed test whose output says tests did not run (`NotExecuted`, `not executed`, `were not run`) is class `environment` |
| `proof-rules-first` | an issue whose criterion only a failing test could prove is blocked before its first build (reason starts `cannot be proven as written`, event `build` `unprovable`); a planner's plan with such a child is not filed (`the plan cannot be proven`); a triage proposal advising non-test proof for a criterion that must keep a test goes to the owner (row `owner`, reason starts `triage advised proof the gate refuses`) |
| `landed-on-main` | waits settle, and wakes fire, only once the issue waited on is on main by git (its merge, or its task branch contained in main), not when ait merely says done; each published issue gets a `landed on main: yes (<sha>)` note |
| `wakes-rechecked` | a blocked issue whose reason ends `wake: <ID> done` is made ready on the first scheduling pass after `<ID>` landed (row `woken`, event `wake`/`woken`); one on a dropped or missing issue becomes `wake: owner` |
| `progress-counts-notes` | after a refusal, a new commit, a builder's own note, or an answer to resubmit unchanged answers it; only a rework that did none of these is `no progress` |
| `submit-key-check` | without `test_keys`, a cited test no green gate passed and whose name the submitted tree never writes is refused at submit (setting `submit_key_check`) |
| `failure-causes` | each failed build's job keeps `fail_cause` (`timeout`, `stalled`, `repeat-call`, `no-commit`, `unproven`, `no-progress`, `budget`, `limit`, `account`, `machine`, `owner-stop`, `other`) and `fail_why`; `aiq stats` has `failures` |
| `red-main-slot` | while main is red and its fix is ready but not running, the next free slot is kept for it (row `idle`, "main is red: the next free slot goes to its fix <ID>") |
| `gate-wait-recorded` | a local gate gets `AIQ_GATE_WAITED_MS` and `AIQ_GATE_NEED_MB`, its run folder's `memory-wait.txt` says how long aiq waited for memory, its `gate` event keeps `waited_ms` and `memory_mb`; `aiq stats` has `gates` |
| `comment-only-round` | a failed review whose findings are all comments or docs goes back once more, past `review_rounds`, once per issue (setting `review_comment_round`) |
| `settings-fit` | a value that names another setting must name one that is set: `set` of a `tier.<name>` whose engine (the part before `:`) has no `engine.<engine>` answers `USAGE` ("... names engine 'opus', but engine.opus is not set ..."), checked only while some engine is set; such a value in the config file raises the standing `config` alarm ("a setting does not fit the rest of the config: ...") once, cleared when it fits; a build whose tier names an unset engine fails before its claim |
| `tracker-hold` | a red whose tracker check (`ait check`) fails only on issues outside the gate holds every gate: rows `waiting` (`gate-environment`, not charged), no `batch` `split`, events `integrate` `tracker-broken` (`ids`, `mode`: `check` or `time`) / `tracker-ok`, one standing `gate` alarm naming the issues; in mode `check` aiq runs `ait check --git` every 5 minutes and lifts the hold once it names none of them; in mode `time` (aiq's check does not name them, or a lifted hold came back within an hour) the gate is tried again after 15, 30, then 60 minutes |
| `start-checks-dependencies` | before any build starts (new, rework, delegation, approve) ait's `needs` blockers and a parent's unfinished children (review children aside) hold it: row `waiting`, reason `needs <ID> (<state>) first (ait)` or `waits for its children to be done first: ...`; a second give-back in a row with no `question:`/`wait:`/`answer:` note and no commit blocks the issue for the owner (event `build` `gave-back`) |
| `flake-regate` | a batch red whose every failing test is known flaky (class `flake`) is gated once more as the same batch, afresh, instead of split (event `batch` `flake-regate`: `members`, `tree`, `tests`); a second such red of the same tree splits (`batch` `split`); a red only on known-flaky tests is never charged, even repeated on the same commit (it waits 15/30/60 minutes and, from the third in a row, raises one standing `gate` alarm naming the tests) |
| `crash-at-peak` | a red (batch too) whose failing lines name a crash code (`-1073740791`, `0xC0000409`, `-1073741819`, `0xC0000005`, `-2147024882`, `0x8007000E`) while this PC's samples show a memory peak during the gate is class `environment` (reason starts `the gate ran through a memory peak (...) and a test process crashed`), once per tip; a batch red of class `environment` is not kept as repeat evidence for its members |
| `frame-inherits-needs` | a framed issue's children are filed with their parent's `needs` links (and `--until` states) |
| `worker-prepares` | `aiq worker` makes its job's worktree (and a review's brief) before its engine starts, and removes a scratch worktree after it; a job it could not prepare keeps `prepare_error` and ends as lost to aiq (`aiq_error`), never charged; `logs/run.log` slow halves carry `over_budget` (steps of 30 s or more) |
| `machine-red-report` | the gate's optional `environment.txt` (first line: why) makes a red class `environment` (reason `the gate reported a machine fault: <why>`); config key `environment_words` adds to aiq's own machine words |
| `reproduced-red` | a suspect or memory-peak red that fails the same tests an earlier real run failed on the same issue and commit is charged at once (`gate-red`, reason starts `the same tests failed again on the same commit`) |
| `broken-tests` | a red whose every failed test fails most recent gates is class `broken`: not charged (`gate-environment`), Waits on me item `Broken test`, events `gate` `broken-test` / `broken-test-cleared`; keys `broken_test_window`, `broken_test_fails` |
| `bundled-ait` | `aiq version --json` answers `ait` (the ait release aiq ships); a project with no ait of its own uses it (`ait_from: bundled`), after a backup (events `ait` `switched` / `switch-refused`); `project add --ait bundled`; an older project ait is a `status` warning and a Waits on me item `Old ait` |
| `ait-backoff` | a project whose ait timed out is not asked again for 10 minutes, doubling up to 2 hours (`AIT_BACKOFF`), and shows on Waits on me |
| `codex-usage` | a job run by `codex exec --json` records its tokens like a Claude job (`tokens_in`/`tokens_out`, `engine_result.usage` in the same four keys: Codex's cache reads and writes taken out of its input; `engine_result.engine` `codex`, `session_id` its thread id, `stretches` its turns, `result`/`is_error` its last message or failure, `terminal_reason` `prompt_too_long` when it ran out of context) and is priced by `aiq price` for its model; `unpriced_jobs` in the numbers (`aiq stats`, Measures); a running Codex command gets the longer quiet time |
| `brief-fits` | `context_tokens` (and `context_tokens.<model>`) and `context_margin_tokens`; a job whose brief cannot fit is never started, or one the engine refused as too long (`terminal_reason` `prompt_too_long`), ends in job state `unfit` and its issue is parked as an aiq fault (`its <kind> job <n> was not run: not started: its brief (...) does not fit the engine's context ...`), event `parked` with `unfit: true`; `brief_room` in job data; review briefs list deleted files by name ("Files deleted") and never require reading them; a review round's `supplied`, `supply_asked`, `supplied_before` and `read_before`; an engine's own error text after `; engine said: ` |
| `capacity-shown` | the dashboard shows the slots a project may use now (its `workers` lowered by the machine-wide cap, fair share and agents' slots) and the scheduler's own reasons: Builders tile note names the binding limit, `/work` has `capacity` and queue entries carry the last tick's `reason`, `/settings` has `machine_cap` and `workers_warning`, action `machine_workers` |
| `broken-merge-proof` | cause `broken-merge` needs a `BROKEN: <file>: <error>` line naming an existing file; any other such line is `unproven` in the `refine` `resolved` event, and the merge is gated |
| `unproven-main` | a red that would be charged while main's tree has no green gate gates main first; only a main that fails one of the same tests takes a red, and machine trouble in main's gate charges nobody |
| `refusal-in-brief` | a build brief carries the refusal however old the last build is and whoever did it, and every failed test when there are more than five; a refusal that later work answered is left out |
| `review-wait-reason` | an unclaimed review's `will` in `/work`, and its `STALLED` line, say why it had not started at the last scheduling tick |
| `flaky-bug` | `flaky_bug_reds`: one P1 bug per known-flaky test that keeps turning the gates of separate changes red (event `flaky-bug` `filed` or `raised`: `test`, `reds`, `days`) |
| `console-colours` | text output on a terminal is coloured by what a row means: red failed, yellow waits for the owner, green published, plain the rest; `NO_COLOR` turns the colours off, `CLICOLOR_FORCE=1` colours text sent to a pipe or file too, but nothing of a `--json` command; `run.log` never carries colour codes |
| `gate-cpu-first` | worker engines and the recheck run below normal priority, the gate, holdout and evidence check at normal, on this PC and on agents; `AIQ_CORES` in both; keys `worker_cores` and `worker_env`; a job's data keeps `cpu` (`slots`, `cores`, `env`); `scheduled_task` of `aiq install` sets priority 5 |
| `gate-rerun` | a red gate's 1 to 20 failed tests are run again with `recheck` on the same tree (key `gate_rerun`); the `gate` event gains `rerun` (`rounds`, `still`, `cleared`, `result`: `green`, `flaky`, `failed`, `undecided`; `why`); the gate gets `AIQ_GATE_RUN` and `AIQ_TREE` and may write `gate-result.json`, without which a passing rerun never turns it green |
| `pre-queue-check` | aiq runs `pregate` itself on a finished build merged with main, before its review (keys `pregate_run`, `pregate_minutes`, `burn_in`): the build's row is `held` meanwhile and takes no worker slot; its job data keeps `precheck` (`state`, `tip`, `base`, `result`: `passed`, `change fails`, `undecided`; `why`, `log`, `burn_in`); event `build` `prechecked` |
| `gate-tries` | `gate_tries` red gates charged to an issue since the owner last answered block it for the owner; failed reviews do not count |
| `batch-culprit` | after a red batch, the member the failure points at is gated alone first: event `batch` `split` keeps `first` (`issue`, `tip`, `by`: `file` or `tests`, `ran`) or null; event `batch` `culprit` (`by`, `right`) once a verdict on that member alone answers |
| `gate-next` | `aiq gate-next <ID> [--off]` and the actions `gate_next`, `gate_next_off`: that issue is gated before the others, alone; events `gate-next` `on`, `off`, `ended`; the Gate page's first table is "In review", with the button |
| `gate-scope` | keys `gate_scope` (`full`, `affected`) and `gate_full_paths`; the gate gets `GATE_SCOPE`, and may say in `gate-result.json` what ran (`scope`); `gate` events gain `scope`; aiq.db schema 5 keeps every run (`gate_runs`), and `gates` holds full results only |
| `full-run` | keys `full_run_landings`, `full_run_hours`; `refs/aiq/verified` is main's newest commit with a full green run; `status` gains `full_run` (`verified`, `pending`, `owed`; null for a project that never needs one); event `main` `verified`; a publish row held for it has `cause: "full-run"` |
| `auto-revert` | key `auto_revert` (on; acts only on a red full run on main, and needs `recheck`): events `main` `revert-started`, `reverted` (`merge`, `revert`, `tests`), `revert-dropped`, `no-revert` (`reason`), `branch-kept`, `send-back-failed`; the revert commit's trailer `Reverts-Merge: <sha>` names the merge |
| `land-now` | `aiq land-now <ID>` and the action `land_now`: one reviewed issue lands without its gate; event `owner` `landed-without-gate` (`merge`, `check`, `protected`), publish `by: "land-now"`; a commit `aiq land` publishes with no green gate gets the event `publish` `without-gate` |
| `command-health` | a project's `test_keys` or `pregate` that keeps failing is paused: `status` gains `broken_commands` (`command`, `error`, `count`, `since`, `paused_until`, `reason`) and a `needs_you` row of kind `command`; Waits on me item `Broken command`; `aiq stats` gains `prechecks` (`runs`, `passed`, `failed`, `undecided`, `undecided_by`, `skipped`, `median_min`) |
| `main-per-test` | a green gate of main counts only for the tests it ran: main failing others is `main_red`, not a broken environment; a broken-environment hold tries again when main changes, and its `waiting` reason names the one issue that may be gated (`only <ID> may be gated`); a pre-queue check asks main about the failed tests alone |
| `pass-rereads` | between the gates of one integration pass the publish queue is drained and every member read again; the healthy members of a green batch that another one stopped are gated again in the same pass; a member with an uncharged red of its own is gated alone; ait's claim limit holds no finished work, and a review it refuses is a `queued` row |
| `namespace-cut` | with `test_keys`, a cited name that only has more namespace in front of exactly one listed test or class is stored as the listed name at submit: event `evidence` `repointed`, `by` `aiq` |
| `account-hold` | an engine that refuses the account (sign-in, the account, billing, or a limit with no known reset) is held on that PC: no job starts there but one every 5 minutes as the test; a refused build is `paused`, any other refused job ends `interrupted` with the event `<kind>` `refused` (`job`, `by`: `signin`, `account`, `billing`, `limit`, or `held` for a job kept from running), neither charged; one `needs_you` row of kind `account` per engine and PC, none for a limit; event `account` `answered` (`job`, `engine`, `machine`, `by`, `since`) lifts it |
| `gate-steps` | a gate that prints `start <step>` and `ok`/`FAIL <step> (m:ss)` has its steps timed: the `gate` event gains `steps`, `steps_open`, `steps_exact`, `gate_seconds`, and `machine` when an agent ran it; `page/gate` gains `steps`; `aiq stats` gains `gate_steps`; key `gate_budget_minutes` |
| `job-causes` | every job that does not end well keeps `fail_cause` and `fail_why`, whatever its kind (new causes `ceiling`, `precheck`, `unread`, `no-verdict`, `released`, `red`, `refused`); `failures` in `aiq stats` has `reviews`; a build blocks after 2 stops of one cause or 4 in all (`build stopped 4 times: ...`) |
| `kept-test-names` | while `test_keys` fails or is paused, cited tests are checked against the names it last printed, else the newest green gate's; a parameterised row (`test:C.M(1,"a b")`) is one key, proven by that row; `GATE_CITED_TESTS` names a row's test without its arguments |
| `skill-lookup` | role skills are found where `claude plugin list --json` says their plugin is, else by its `plugin.json`; event `skills` `missing` only when what is missing changes, `skills` `found` after; `status` gains `missing_skills` (`kind`, `skills`, `reason`) and a `needs_you` row of kind `skills`; Waits on me item `Missing skill` |
| `peak-program` | a red or time limit given to a memory peak names the largest program outside aiq's jobs; a sample with `top` has `outside` (`name`, `count`, `mb`) |
| `build-token-limits` | `stuck_tokens` and `build_tokens_max`, fixed limits on every build instead of a multiple of recent builds; cause `stuck`, event `build` `warned`; `limits` on a job's card |
| `owner-only` | with `AIQ_JOB_TOKEN` set (every process of a job, and every command of a project's config) aiq answers `REFUSED` to all but the commands that read; event `owner-only` `refused` (`command`, `job`); every file the referee's commands name is protected |
| `money-sources` | money says whether it is the whole cost (`money_complete`, `run_cost_complete`) and who said so (`money_sources`, `run_cost_from`) |
| `landed-issues` | `landed_issues` in `aiq stats`: percent right the first time and without the owner, medians and 95th percentiles per issue, what faults cost |
| `one-engine` | nothing starts in a checkout while a command of a lost aiq still runs there: it is stopped, or waited for (`Leftover process` on Waits on me) |
| `gate-expires` | a gate's result counts only while its commands, and the outside files they name, are the same; key `gate_fingerprint` for what they do not name |
| `review-per-submission` | a review counts only for the submission it was added for; older unfinished ones are dropped, and a queued merge is checked again before main moves |
| `stacks` | a branch built on another unlanded issue is reviewed on its own part and lands only after what it carries |
| `refine-check` | the merge a `refine` job made of a conflict passes the pre-queue check before a gate takes it |
| `rerun-verdict` | with `recheck` set, a failed test that reruns repeat on one member of a red batch, and that passes without it, sends that member back without a gate of its own: event `batch` `settled` (`proven`, `tests` or `reason`) |
| `handoff-proof` | a `review:` proof may name `handoff` or `note <n>`; the reviewer then reads that text as the builder's claim |
| `merged-result-diff` | a protected change is what landing the branch would change on main, and a reviewer reads only the branch's own work, also after it merged a sibling and main |
| `worker-env-drop` | key `worker_env_drop`: variables engines, gates and checks do not inherit; a job's data keeps it in `cpu.drop` |

Every new optional ability adds a name here and a changelog line.

## 2. Common shapes

**Issue ids** are ait's (`APP-1-00`). **Commits** are full 40-character
hex SHAs. **Times** in `*_ms` fields are milliseconds since 1970 (UTC);
ISO strings come from ait unchanged.

**An issue row** (in `aiq tick`'s `issues`, `aiq land`'s `results`, and
`aiq status`'s `queue`):

| Field | Type | Meaning |
|---|---|---|
| `issue` | string | the issue id (absent on a publish-queue row, which has `sha`) |
| `state` | string | what happened or why it waits, see below |
| `reason` | string, optional | why, in plain English |
| `job` | number, optional | the aiq job this row is about |

Row states the tests assert: `published`, `held`, `behind`, `queued`,
`dropped`, `waiting`, `refused`, `submitted`, `interrupted`, `released`,
`conflict`, `paused`, `error`. A `refused` or `waiting` row may carry
`cause`: `gate-red`, `conflict`, `review`, `broken-merge` (a refine job named
the file and error that stop the merged result building), `held-twice`, or `gate-environment` (a red
that was not the change's: it waits in review, not charged). A row in state `error` also has `next` when aiq knows
what to run.

**A publish** (`aiq land`'s answer, and each row of `results`):

| Field | Type | Meaning |
|---|---|---|
| `state` | string | `published`, `held`, `behind`, `queued`, `dropped` |
| `how` | string | `ff` (main fast-forwarded and the checkout updated) or `ref` (main moved, checkout not on main) |
| `paths` | array of strings | with `held`: the owner's dirty paths in the way |
| `behind` | string | with `behind`: the queued publish it waits for |
| `queued` | boolean | whether the publish waits in the queue |

## 3. Errors and exit codes

Every failure prints one object on stdout with `--json`:

```json
{"error": {"code": "REFUSED", "message": "...", "retryable": false, "next": "aiq allow APP-1-00"}}
```

`next` (what to run next) and `details` are optional. Without `--json` the
message goes to stderr, ending in `NEXT: <command>` when there is one.

| Code | Exit | HTTP | Meaning |
|---|---|---|---|
| (none) | 0 | 200 | ok |
| `GIT` | 1 | 500 | a git command failed |
| `IO_ERROR` | 1 | 500 | a file could not be read or written |
| `DB_ERROR` | 1 | 500 | aiq.db failed |
| `AIT` | 1 | 500 | an ait call failed (`details` carries ait's own error) |
| `AIT_TIMEOUT` | 1 | 500 | an ait call ran past its time limit and was stopped (retryable; it may or may not have taken effect) |
| `AIT_BACKOFF` | 1 | 500 | the project's tracker timed out recently and is not asked until its wait is over (retryable) |
| `UNAVAILABLE` | 1 | 500 | a download (`aiq update`) could not be made; `retryable` is true |
| `USAGE` | 2 | 500 | a wrong command, option or value |
| `CONFIG` | 2 | 500 | the config, or a tool it names, is wrong or missing |
| `NOT_FOUND` | 3 | 404 | no such project, job, route or commit |
| `REFUSED` | 4 | 500 | a rule says no (see `message` and `next`) |
| `NOT_FAST_FORWARD` | 4 | 500 | the commit does not contain main; rebase it |
| `BUSY` | 5 | 500 | another aiq holds the lock, or aiq.db is busy; `retryable` is true |
| `NOTHING_TO_DO` | 6 | 500 | there is nothing to publish or run |
| `CHECK_FAILED` | 7 | 500 | a check found problems (`lint-prompts`, `submit`, `agent --check`) |
| `UNREACHABLE` | 5 | 500 | the host (or an agent) did not answer; `retryable` is true |
| `PROTOCOL` | 1 | 500 | the other PC answered something aiq cannot read (often different aiq versions) |
| `AGENT_LOST` | 5 | 500 | the agent running a job or gate stopped answering; `retryable` is true |
| `AGENT_FAILED` | 1 | 500 | a gate step could not be run on the agent; `retryable` is true |
| `UNAUTHORIZED` | - | 401 | the LAN dashboard was asked without a valid device token (HTTP only) |

`retryable: true` means the same call may succeed later unchanged.

## 4. CLI with `--json`

Every command takes `--json`, `--repo <path>` or `--project <name>`, and
`--config <file>`. Only the fields listed here are part of the contract.

| Command | Answer |
|---|---|
| `version` | `{"version", "schema", "api", "features"}` (section 1) |
| `install` | `{"created": bool, "gate_worktree": string, "scheduled_task": string}` |
| `status` | `{"main": {"sha", "subject"}, "checkout": string, "gate_worktree": {"present": bool}, "queue": [publish rows], "run": {"stale": bool, "minutes_ago": number or null}, "main_red": null or {"bug", "tests"}, "needs_you": [{"kind", ...}], "paused": null or string}`; with `--line`, `{"line": string}` |
| `land <rev>` | a publish (section 2) |
| `tick` | `{"issues": [issue rows], "results": [publish rows], "canary": {"state": "ok" or "alarm"}}` |
| `run` | one `{"tick", "project", "pass"}` object per line, `pass` being a `tick` answer; `BUSY` when another `aiq run` holds the machine |
| `project remove` / `project pause` / `project resume` | `{"project", "removed": true}` / `{"project", "project_paused": string or null}` |
| `project add` / `project list` | `{"project", "path", "config", "ait", "ait_from"}` / `{"home", "projects": [{"name", "path", "weight", "ait", "ait_from"}]}`; `ait` is the command aiq runs for the project's ait and `ait_from` where it came from (`registry`, `config`, `AIT_EXE`, `bundled`, `PATH`); in `project list` a project whose repository or config cannot be read has `ait: null` and the reason in `ait_from` |
| `workers [<n>\|off]` | `{"workers": number or null}` |
| `start <ID> --as <s>` | `{"dir": string, "generation": string, "brief": path}` |
| `submit <ID> --as <s>` | `{"state": "submitted"}`, or `CHECK_FAILED` naming what is missing |
| `delegate <ID>...` | `{"delegated": [{"issue", "state": "queued"\|"waits on you"\|"in review"\|"nothing to do", "reason"}], "queue": [{"issue", "now", "at"}]}`; a queued issue starts in a later tick (`tick` rows `building`, `rework` or `framing`, reason `delegated by the owner`) |
| `log <job>` | `--digest`: `{"kind", "state", "digest": {"result": ...}}`; for a gate job `{"kind": "gate", "state": "ok"\|"failed"\|..., "log", "step", "errors"}`; `--tail n`: `{"tail": [lines]}` |
| `trial` | `{"impact": {"arms": [{"arm", "reviews", "rejected", "passed", "missed"}]}, "decisions", "policy"}` |
| `replay --policy <p>` | `{"policy", "picks": number, "differ": number, "picked", "alternative"}` |
| `update` | `{"from", "to", "exe", "previous"}`; with `--check`, or when nothing is newer: `{"version", "api", "schema", "exe", "pid", "previous", "latest", "newer"}`; `--rollback` answers like an update |
| `regate <ID>` | `{"issue", "state": "in_review", "from", "tip"}`; `REFUSED` or `BUSY` saying why not |
| `gate-next <ID> [--off]` | `{"issue", "gate_next": bool, "ahead": number}` (`ahead`: older marks before it; absent with `--off`); `REFUSED` when it is not in review or in a worker, `NOTHING_TO_DO` when `--off` finds no mark |
| `land-now <ID>` | `{"issue", "state": "published", "merge", "check": text, "protected": [paths]}` (`closing`: why the tracker could not be told yet); `REFUSED` or `CHECK_FAILED` with the reason, and then nothing landed |
| `unpark <ID>` | `{"issue", "parked": false}`; `NOTHING_TO_DO` (exit 6) when it is not parked |
| `marker add` / `marker list` | `{"markers": [{"name", "at_ms"}]}` |
| `pause` / `resume` | `{"project", "paused": bool, "reason"}` (`status` then shows the reason in `paused`) |
| `clean-room [on\|off]` | `{"clean_room": bool}` |
| `lint-prompts` | `{"prompts": [{"prohibitions": [...]}]}`, `CHECK_FAILED` when one breaks a rule |
| `stats` | `{"since_ms", "projects": [...]}`; each project has `tokens_per_publish`, `tokens_by_spend` (`build`, `rework`, `verify`, `refine`, `other`: `{"tokens", "jobs", "per_publish"}`), `build_tokens_by_attempt` (`[{"attempt": 1\|2\|3\|"4+", "jobs", "tokens", "median", "resumed", "at_ceiling"}]`), `cache_read_pct`, `new_tokens`, `new_tokens_per_publish`, `cache_read_tokens`, `redone`, `redo_rate`, `failures` (`{"builds": {cause: n}, "reviews": {cause: n}, "refusals": {cause: {prefix: n}}}`) and `gates` (`{"runs": [{"at_ms", "result", "seconds", "waited_ms", "memory_mb"}], "memory_mb_max", "tests": [{"test", "runs", "last5_min", "last5_max"}]}`); its other fields are not part of the contract yet |
| `agent --check` | `{"host", "checks": [{"name", "ok", "detail", "fix"}], "projects_ok": [names], "ready": bool}`; `CHECK_FAILED` (exit 7) when no project can run here. Without `--check` it prints the checks, then runs until stopped |
| `machines` | `{"machines": [{"name", "role": "host"\|"agent", "online": bool, "busy", "slots", "version", "seen", "missing": [checks]}], "migrate": null or {"to", "state"}}`; `machines forget <name>`: `{"forgotten"}` |
| `migrate` | `--to <agent>`: `{"to", "state": "draining", "started", "from"}`; `--cancel`: `{"migrate": null}`; alone: `{"migrate": null or {"to", "state": "draining"\|"ready"\|"done"\|"failed", ...}}` |
| `allow <ID>` | `{"issue", "tip", "paths", "print"}`: the protected paths and the fingerprint of their change that is now allowed |
| `price`, `push`, `prohibitions`, `boot-cost` | an object; their fields are not part of the contract yet |

## 5. HTTP API (`aiq serve`)

`aiq serve [--port n]` listens on `127.0.0.1` only (default port 7420). The
first line it prints is `{"url": "http://127.0.0.1:<port>/"}`. Each request
runs on its own thread. Answers are JSON. An error answers
`{"error": {"code", "message"}}` with the HTTP status from section 3.

### Reading (GET)

| Path | Answer |
|---|---|
| `/api/projects` | `{"projects": [{"name", "path"}]}` |
| `/api/<p>/bridge?range=24h\|7d\|30d\|all` | the whole Bridge: `{"project", "tiles": [{"label", "value", "note", "tone"}], "links": [{"project", "state": "in sync"\|"mismatch"\|"unreachable", "version", "latency_ms", "last_ok", "mismatches"}], "lanes", "charts": {"markers": [{"name", "at_ms", "until_ms", "auto", "kind": "owner"\|"setting"\|"delegate"\|"breaker"}], ...}, "measures", "last24", "dora", "log", "stalled", "waits"}` |
| `/api/<p>/bridge_core` | the part from aiq.db and git: the same fields, with the tiles that need ait marked `"loading": true` and `links` empty |
| `/api/<p>/bridge_ait` | the part that asks ait: `{"tiles" (Needs you, Gate), "queued", "links", "stalled", "idle", "waits", "delegated", "wip_warning"}`; `queued` lists your delegations first (`kind: "delegated"`), then ait's queue (`kind: "queued"`); `wip_warning` is text while `workers` is above ait's `wip.in_progress`, else null |
| `/api/*/bridge` | `{"all": [one Bridge per project], "range"}` |
| `/api/<p>/waits`, `/work`, `/settings` | the pages' data (`waits`: `{"items": [{"kind", "id", "headline", "facts", "findings", "ask", "options": [{"label", "do"} or {"label", "job"} or {"label", "link"}], ...}]}`; `work`: issues in ait's board order with `chips` and `group`; `settings`: also `overridden`, `config_file`, `protected_paths`, `baseline`, `for_hours` (the lengths a value may be set for), and `all`: one object per key, `{"key", "group", "kind", "choices", "help", "default", "file", "dashboard", "until_ms", "value", "edit", "timed", "lan"}`, where a missing layer is null, `value` is the value in force, `edit` is `live`, `local` (a command or path), `identity` (names branches, folders or sessions) or `restart`, `timed` says whether it may be set for a while and `lan` whether the LAN dashboard may change it). `bridge` and `bridge_core` gain `settings_changed`: `[{"key", "value", "until_ms"}]`, the keys the dashboard has changed now |
| `/api/<p>/measures` | goal measures week by week: `{"weeks": [monday_ms], "questions": [{"name", "series": [{"key", "label", "unit", "better", "points": [number or null per week], "baseline": [{"week_ms", "value"}], "note"}]}], "markers", "baseline", "measured_from"}`; `null` is "not measured" |
| `/api/<p>/page/<name>` | a detail page: `{"cards": [...], ...}`; names: `builders` (`time` answers with it), `ship`, `gate`, `machines`, `agents`, `cost`, `dora` |
| `/api/version` | `{"version", "api", "schema", "exe", "pid", "previous"}` (`previous`: the version a rollback brings back, or null) |
| `/api/update/latest` | `{"tag", "newer": bool, "zip", "sha256"}` |
| `/api/<p>/job/<n>` | one job, with `steps` (the last 400: `{"kind": "says"\|"tool"\|"error"\|"end", "text"}`), `dir` (its worktree), `stoppable`, `cost_usd` (as its engine reported: the running total of its engine session), `run_cost_usd` (this run alone, by your prices else the engine's figure, as every page counts it), `run_cost_complete` (false: some of it is not known), `run_cost_from` (`prices` or `engine`) and `subagent_tokens_in` |

### Writing (POST `/api/<p>/action`)

The body is `{"do": <action>, ...}`. A POST is accepted only from the
dashboard page itself: the `X-Aiq: 1` header, and an `Origin` that is
absent or the server's own `http://127.0.0.1:<port>` / `http://localhost:<port>`.
Anything else answers 403. Actions include `marker` (`text`), `answer`,
`refuse`, `drop`, `allow`, `promote` (`id`, `text`), `approve` (`id`; answers
like `aiq approve`), `point_noted` (`id`: a point's number), `regate` (`id`; answers
like `aiq regate`), `unpark` (`id`; answers like `aiq unpark`), `gate_next` and `gate_next_off` (`id`; answer like `aiq gate-next`), `land_now` (`id`; answers `{"issue", "state": "landing"}` at once, and the Gate page's "In review" row says how it went; `REFUSED` over the LAN), `overrule` (`id`: a triage job's number), `fix_link`, `set`
(`key`, `value`: text, a number or true/false, `""` going back to the file;
optional `for_hours`: 4, 24, 72 or 168, or 0 for until reset; answers
`{"key", "value", "until_ms"}`; any config key aiq knows, family keys
included; a value it refuses (also one that does not fit the rest, such as
a tier naming an engine that is not set), a missing or non-text value, or a timed
`identity`/`restart` key answers `USAGE`; an `identity` key while a job of
the project runs answers `REFUSED`), `stop` (`id`: a job;
only a running build, else `REFUSED`), `machine_workers` (`value`: a whole number or `off`; sets the
machine-wide cap like `aiq workers`, answers `{"machine_cap"}`; allowed
over the LAN like other limits), `unqueue` (`id`: a commit or its
start; 404 when not queued), `push` (`id`: a commit on main, or empty), and
the delegation actions the pages use. `POST /api/update` (`{}`: the latest
release; `{"rollback": true}`) and `POST /api/update/upload` (the exe or
zip as the body) follow the same rule and answer like `aiq update`, plus
`"restart": true` when the server is about to restart itself on the new
exe (same port; `pid` in `/api/version` changes when it is back). A table cell `{"button", "do", "id"}`
is a button that posts that action. Their answers are not part of the
contract yet.

### From another device (`aiq serve --lan`)

The first line then also has `"lan": {"url", "port", "fingerprint":
"sha256:<hex>", "allow": [ranges]}`. The HTTPS port serves the same page and
API, plus `GET /login` (the sign-in form) and `POST /login` (form body
`token=<token>`: 303 to `/` with the cookie `aiq_device`, or 401). Without a
valid `aiq_device` cookie, a page answers 303 to `/login` and `/api/...`
answers 401 `UNAUTHORIZED`. A POST's `Origin`, if sent, must be
`https://<Host>`. `POST /api/update` and `/api/update/upload` answer 403
`REFUSED`. A `set` of a key whose `lan` is false answers `REFUSED`. `aiq remote add <name> --json` answers `{"device", "token"}`;
`list`: `{"devices": [{"name"}]}`; `remove`: `{"removed"}`.

### Other PCs (`aiq agent`)

Every PC answers like the host for its own dashboard. On the host:

| Route | Answer |
|---|---|
| `GET /api/machines` | as `aiq machines` |
| `POST /api/machines/migrate` | `{"to": <agent>}` starts a handover (as `aiq migrate --to`); `{}` cancels it |

On the HTTPS port only, for agents (the `X-Aiq-Token` header carries the
device token from `aiq remote add`; no cookie, no `X-Aiq`):
`POST /agent/hello` (the agent's checks, slots and version),
`POST /agent/poll` (`{"running": [ids]}` in; `{"tasks": [...], "stop":
[ids], "migrate": null or {...}}` out), `GET /agent/bundle/<task>?have=`
(a git bundle of the task's commit), `POST /agent/file/<task>?name=` (a
result file, up to 512 MB), `POST /agent/done/<task>`, and
`/agent/migrate/{db,git/<p>,heads/<p>,remotes,done,failed}` for the agent a
handover goes to. These routes are for aiq itself; their bodies are not
part of the contract yet.

## 6. Changelog

- **2026-12-30, api 1 (latest)**: `range=all` on the Bridge and every
  `page/<name>` covers everything since the project's first event
  (additive). A page answers with `from_ms`, its window's start (Machines:
  the PC's first sample). With it,
  `page/dora`'s table has a third row, "All time". A chart's `step_ms` may
  be a week (its `edges_ms` are Mondays) past 120 days.
- **2026-12-30, api 1**: a gate's steps are drawn when a line comes
  late, and past gates have theirs (additive). `gate` events gain
  `steps_placed` (`measured`, `order`, `none`); `steps_exact` is now true
  when it is `measured`, which allows 3 seconds or 3% of the gate's time.
  `page/gate`'s `steps.runs` always has `steps_placed` and holds gates from
  before steps were timed; `trend` there and `gate_steps` in `aiq stats`
  gain `need` (gates needed to compare) and count those gates too.
- **2026-12-30, api 1**: fixes, no new fields. `gate_steps` leaves
  out a step none of the last 5 gates ran. A merge an older aiq queued may
  be `dropped` (`submission-changed`). The advice after a stop says how
  often the build was stopped. A `review:` proof whose handoff or note an
  older aiq did not show is held with that reason. The `protected` list no
  longer has the files a `check.<name>` is only given to look at.
- **2026-12-30, api 1**: a rerun may charge a member of a red batch
  (feature `rerun-verdict`). New event `batch` `settled`; such a refusal has
  cause `gate-red`, as after a gate; event `batch` `culprit` may come in a
  later pass than its `split`.
- **2026-12-30, api 1**: a resolved conflict is checked with
  `pregate` before its gate (feature `refine-check`). A `refine` row may be
  `held` (its check runs) or `superseded` (submitted again meanwhile, nobody
  charged); event `build` `prechecked` also comes for a refine job, and event
  `refine` `broken` for a merge the check sent back.
- **2026-12-30, api 1**: branches built on another unlanded issue
  (feature `stacks`). A row that waits for one has `waits_for`; event
  `stack` `waiting` (`waits_for`, `reason`) comes once per change; new
  refusal cause `stack`, which is never counted; `aiq status --json` gains
  `stacked`; Waits on me gains the kind `Stacked branches`; a review job's
  data has `below`.
- **2026-12-30, api 1**: a `review:` proof may name `handoff` or
  `note <n>` (feature `handoff-proof`): the reviewer reads that text, and
  `aiq submit` refuses a proof that names one the issue does not have.
- **2026-12-30, api 1**: a branch is compared with what landing it
  would change (feature `merged-result-diff`), so work main already has is
  never counted as the branch's. A review job's data has `base_unsure`.
  aiq keeps refs under `refs/aiq/base/` while such an issue is open.
- **2026-12-30, api 1**: one review per submission (feature
  `review-per-submission`). A review aiq adds counts only for the submission
  it was added for; an unfinished older one is dropped (row and event
  `verify` `superseded`: `parent`, `sha`, `reason`; row `stopping` while its
  reviewer is stopped). New cause `superseded`. A queued merge whose issue
  was submitted again is `dropped` with `cause` `submission-changed` (event
  `publish` `submission-changed`: `sha`, `reason`), and `held` with `cause`
  `tracker` while ait cannot be asked. A review job's data has `submission`.
- **2026-12-30, api 1**: a gate's result expires when the gate
  changes (feature `gate-expires`). A result counts only under the gate,
  evidence check, holdout and recheck commands, and the content of the files
  outside the repository they name, that it was earned under. A queued
  merge whose gate changed is `dropped` with `cause` `gate-changed` (event
  `publish` `gate-changed`: `sha`, `reason`) and gated again, uncharged;
  the ref of an entry made by `aiq land` ends in `-hand` and is exempt. New
  key `gate_fingerprint`. A green used again runs `evidence_check` again.
- **2026-12-30, api 1**: one engine per checkout (feature
  `one-engine`). A `building` row and a gate's `waiting` row can carry the
  reason `what an aiq that is gone started ... still runs in <folder>;
  nothing else starts there until it ends`; Waits on me item `Leftover
  process` after 30 minutes; the `job` `interrupted` event gains `left`. A
  job whose agent stopped answering has `aiq_error` (`agent lost: ...`) and
  is no longer charged.
- **2026-12-30, api 1**: money and tokens that say what they leave
  out (features `money-sources`, `landed-issues`). `aiq stats` gains
  `money_complete`, `money_sources`, `money_from` and `landed_issues`; a
  day, an issue and a job on the Cost page and an agent gain
  `money_complete`; a job gains `run_cost_complete` and `run_cost_from`
  (`prices`, `engine`). A day's `money` is null, not 0, when nothing is
  known. When several prices match a model, the longest name counts.
  **`budget.<kind>` counts each request once**: an engine repeats a
  request's usage on several lines, and each was added, so a job used to be
  stopped at a fraction of its budget. Budgets set before now last longer.
- **2026-12-30, api 1**: a job cannot act as the owner (feature
  `owner-only`). With `AIQ_JOB_TOKEN` set, every command that changes
  something answers `REFUSED` (exit 4) and writes the event `owner-only`
  `refused` (`command`, `job`); aiq sets that variable for every command it
  runs from a config. `aiq worker` needs its job's token. More files are
  protected: all that `gate`, `holdout`, `recheck`, `pregate`,
  `evidence_check` and `check.<name>` name, not only the last one of the
  first three. A job aiq gave up stays given up when its worker ends late.
  New key `worker_env_drop` (feature `worker-env-drop`).
- **2026-12-30, api 1**: fixed token limits for builds (feature
  `build-token-limits`). New keys `stuck_tokens` (5000000) and
  `build_tokens_max` (15000000). The key `first_build_ceiling` is no longer
  read: a config that has it still loads, with a line in `warnings` of
  `aiq status`. A build job's data has `ceiling` (the limit),
  `ceiling_from` (what its session had read before) and `stuck_tokens`;
  `ceiling_why` is no longer written. New cause `stuck`; new event `build`
  `warned` (`job`, `reason`, `cause`) for the first, uncharged one.
  `build_tokens_by_attempt` gains `stuck`, and a job's card gains `limits`
  (`tokens_max`, `read_before`, `stuck_tokens`).
- **2026-12-30, api 1**: every ended job names its cause (feature
  `job-causes`, additive). `fail_cause` and `fail_why` are set on jobs of
  every kind, not only builds, with the new causes `ceiling` and `precheck`
  (both were `other`), `unread`, `no-verdict`, `released`, `red` and
  `refused`. `failures` in `aiq stats` gains `reviews`. An issue is blocked
  after two stops of the same cause or four in all, no longer after any
  two; new block reason `build stopped 4 times: ...`. A `build` event of a
  stop gains `cause`; a new `verify` `unread` event has `count` and
  `files` (the first ten).
- **2026-12-30, api 1**: role skills are found again after a plugin update
  (feature `skill-lookup`). Event `skills` `missing` comes once per change,
  not once per job; new event `skills` `found`; `aiq status --json` gains
  `missing_skills`, and `needs_you` the kind `skills`. A job whose skills are
  all missing gets `--disable-slash-commands` and no `Skill` tool.
- **2026-12-30, api 1**: a memory peak names a program (feature
  `peak-program`). The reason of a red, or of a time limit, at a memory peak
  ends with the largest program outside aiq's jobs and its size, on Windows;
  a sample with `top` gains `outside`.
- **2026-12-30, api 1**: test names while `test_keys` fails (feature
  `kept-test-names`). A failing or paused `test_keys` no longer switches the
  check at submit off: the names it last printed, else the newest green
  gate's, stand in, and a name the submitted tree writes still goes on. A
  `test:` key keeps its parenthesised arguments, spaces and commas included;
  such a row is no longer proven by another row of its test.
  `GATE_CITED_TESTS` has the test's name without them. The `test_keys`
  `failed` event's `stderr` is the first line with `error` in it, else the
  last.
- **2026-12-30, api 1**: the gate's steps (feature `gate-steps`,
  additive). A `gate` `green` or `red` event gains `steps` (`name`, `start`,
  `seconds`, `ok`, `after`), `steps_open` (`name`, `start`, `after`),
  `steps_exact` and `gate_seconds` when the gate printed at least two
  finished steps, and `machine` when an agent ran it. `page/gate` gains
  `steps` (`runs`, `budget_minutes`, `trend`, `days`). Each project in
  `aiq stats` gains `gate_steps` (`runs`, `machine`, `steps[]` with `step`,
  `before` and `now` in seconds, `before` null with too few gates, `runs`,
  `slower`, `first`, `last_to_finish`). New setting `gate_budget_minutes`
  (0, off).
- **2026-12-30, api 1**: `aiq trial lead` makes no comparison
  while either arm has a job of unknown cost: the verdict reads
  `inconclusive: incomplete costs (...)`, and each arm gains
  `spend_complete` (false when any of its jobs has unknown cost).
- **2026-12-28, api 1**: the delegation pilot (feature
  `lead-trial`). New settings `lead_trial` (`off`, `pilot`, `on`),
  `lead_when` (`deep` or `label:<name>`), `lead_max_delegations` (4) and
  `prompt.lead`. New command `aiq trial lead` (`trial`, `lead_when`,
  `arms[]` with `arm`, `enrolled`, `landed`, `open`, `spend`,
  `spend_per_landed`, `interval_90`, `jobs`, `unknown_cost_jobs`,
  `landed_without_owner`, `owner_actions_per_landed`,
  `review_refusals_per_issue`, `gate_reds_per_issue`, `ceiling_stops`,
  `cut_offs`, `recoveries`, `delegations`, `over_budget_jobs`,
  `median_hours_to_main`; `verdict`; `pilot_size`). New event `lead` /
  `enrolled` (`arm`, `reason`, `at`, `phase`). Build job data gains `lead`
  (`arm`, `reason`, `phase`, `enrolled_at`, `offered`, `recovering`,
  `max_delegations`); claude jobs' `engine_result` gains `run`
  (`delegations`, `child_models`, `peak_context`, `engine_version`) and
  `subagent_tokens.models` (usage per subagent model, which then prices
  them). A build of an enrolled issue with `subagents = on`, or whose
  command forbids `Agent` or `Task`, is refused before its claim (CONFIG).

- **2026-12-28, api 1**: an engine that refuses the account holds
  its PC, not the issues (feature `account-hold`): a `needs_you` row and a
  Waits on me item of kind `account`, a build row `paused`, a worker row
  `put_back` (`kind`, `job`, `reason`) for any other job, the events
  `<kind>` `refused` and `account` `answered`, and the failure cause
  `account`. Such jobs no longer count toward the breaker or triage's
  tries. `aiq delegate --now` starts no job under this hold or a plan usage
  limit. A limit whose reset the engine did not name is tested every 5
  minutes; it held builds for 30 and opened the breaker.

- **2026-12-23, api 1**: a project command that keeps failing is
  paused and shown to the owner (feature `command-health`). The event
  `test_keys` `failed` is written once per commit and cited tests, and gains
  `tip`; a listing that failed is tried once more after 15 minutes. A
  `prechecked` reason may start with `not run: `, names the tests that had
  failed when the time ran out, and says how many of the `burn_in` runs of
  the new tests were done.
  Blame on main is decided per test (feature `main-per-test`). A main-red
  bug may be an open one that already named the test; only a bug with the
  note `origin: aiq main-red` is dropped when main is green again.
  With `test_keys`, extra namespace in front of one listed test no longer
  sends work back (feature `namespace-cut`).
  Finished work moves on within one pass (feature `pass-rereads`). The
  `first` of a `split` event may come from a sample of one failed test per
  class. The free commit a gate is said to need is the median of past gates
  and a quarter more, at most the largest, and no less than the newest gate
  used when that one was red and ran out of commit.
- **2026-12-22, api 1**: a build that waits on a command or
  subagent it left in the background gets `stall_tool_minutes` of silence,
  not `stall_minutes`; stopped after that, its reason says `with background
  work still running` (feature `background-work`). An agent PC now uses its
  own `stall_tool_minutes`, as documented; it always used 90.
- **2026-12-22, api 1**: fixes to blame and waiting.
  `broken-merge` needs a named file and error; the `refine` `resolved` event
  gains `unproven` (text or null) (feature `broken-merge-proof`).
  Main is gated before a branch is charged when main's tree was never gated
  green (`unproven-main`).
  A build brief always has the refusal, and all the failed tests when more
  than five (`refusal-in-brief`).
  An unclaimed review's `will` in `/work` and its `STALLED` line give the
  reason, and an idle row of `workers` may have `stage` `review` or `all`
  (`review-wait-reason`).
  New config key `flaky_bug_reds` (3) and event kind `flaky-bug`
  (`flaky-bug`).
  Text output on a terminal is coloured by row state, and every line there
  starts and ends with a reset code. `--json`, pipes, files and `run.log`
  are unchanged unless `CLICOLOR_FORCE` is set, which colours text sent to
  a pipe or file but nothing of a `--json` command (`console-colours`).
  A review verdict's remarks have kinds: `bug:`, `gap:` and `tidy:` lines
  (feature `review-kinds`). The `review` `point` event gains `class`
  (`bug`, `gap` or `tidy`; absent on older ones) and, for a gap that keeps
  its parent open, `holds` (the parent's id); it is also recorded for a
  verdict that cannot be used. `followups` on `verify` events holds the
  text of every remark. `waits.points` lists no `tidy` and no held gap; an
  item gains `class`, `says` and `why` (texts, may be empty), and `points`
  gains `group` (the points on the same issue and file, the first one
  included) and, for two or more, `file_group` (`label`, `do`, `id`). New
  action `point_file_group` (`id`: numbers with commas; answers `{"points",
  "state": "filed", "issue"}`). New event kind `gap`: `filed` (`issue`,
  `gaps`), `owner` (`reason`, `gaps`) and `kept` (`job`, `main`). An issue
  in `/work` may have the chip `kept open: <n> promise(s) to check`. A
  build of aiq's own check issue may end `done` with no commit. The action
  `drop` fails, and drops nothing, while that check issue cannot be filed.
  `owner_touches` gains `remarks` and `remarks_per_100` (null when nothing
  was published).
  Workers run below normal priority and gates at normal, each told its
  cores in `AIQ_CORES`; new config keys `worker_cores` (0) and `worker_env`
  (`gate-cpu-first`).
  A red gate's failed tests are run again before anyone is blamed: new key
  `gate_rerun` (on, needs `recheck`), `gate` event field `rerun`, and the
  gate's optional `gate-result.json` (`gate-rerun`).
  Finished builds are checked with `pregate` by aiq before their review:
  new keys `pregate_run` (on), `pregate_minutes` (20) and `burn_in` (5),
  event `build` `prechecked` (`pre-queue-check`). New key `gate_tries` (2):
  an issue's second charged red gate waits for the owner (`gate-tries`).
  `batch_max` is 5 by default (was 3); a red batch gates its likely culprit
  first (`batch-culprit`).
  New command `aiq gate-next <ID> [--off]` with its actions, and the Gate
  page's table "In review" (`gate-next`).
  Affected-only gates before merging, off by default: new keys
  `gate_scope`, `gate_full_paths`, `full_run_landings` (10) and
  `full_run_hours` (3), `GATE_SCOPE` for the gate, `scope` in
  `gate-result.json` and in `gate` events, `full_run` in `status`, event
  `main` `verified`, publish cause `full-run` (`gate-scope`, `full-run`).
  New key `auto_revert` (on): the one landed issue that broke a full run is
  taken back off main (`auto-revert`).
  New command `aiq land-now <ID>` and action `land_now` (`land-now`).
  aiq.db schema 5: an older aiq does not open it.
- **2026-12-21, api 1**: the dashboard shows the scheduler's own
  capacity and reasons (feature `capacity-shown`). The Builders tile's
  value is builds over the slots the project may use now (its `workers`
  lowered by the machine-wide cap, fair share and agents' slots), and its
  note names the binding limit. `bridge_ait` `idle` reads `N of M worker
  slot(s) idle: <why>`, M being those slots and every running job but
  gates taking one; `<why>` is the last scheduling tick's own reason, or
  says the next scheduling tick decides when that decision no longer
  applies. `/work` gains `limit` (text or null), `capacity`
  (`{"own", "machine_cap", "local", "remote", "kept", "slots", "limit":
  "own"|"machine"|"fair share", "limit_text"}`) and a `reason` on each
  `queue` entry; its `workers` is now the slots the project may use.
  `/settings` gains `machine_cap` (number or null) and `workers_warning`
  (text while `workers` is above the cap, else null). `settings_changed`
  lists a machine-wide cap as `machine-wide workers cap`. New action
  `machine_workers` (`value`: a number or `off`; allowed over the LAN like
  other limits);
  setting the cap writes a `setting` event `machine_workers` in every
  registered project. Charts gain `slots`; machine samples gain `slots`
  and `occupied` (`cap` keeps meaning the project's `workers`). The idle
  row for a cap that leaves enough physical slots but keeps some for other
  projects now says `fair share: ...` (it said the machine was busy).
- **2026-12-21, api 1**: the planner picks each child's build
  tier and risk (feature `planner-child-tier`). A planner's `child:` line
  may carry `| tier: light|standard|deep` (filed as ait `--agent`) and
  `| risk: low|standard|high` (filed as the label `risk-<x>`) beside
  `| review: <tier>`, in any order after the criteria. The `frame` `framed`
  event gains `fields`: per child `id`, filed `tier`, `risk`, `review`, the
  planner's `asked` values.
- **2026-12-21, api 1**: settings are checked against each other
  (feature `settings-fit`): saving a `tier.<name>` whose engine is not set
  answers `USAGE`, and such a value in the config file is one standing
  `config` alarm. A tracker check failing on issues outside the gate holds
  every gate until aiq's own `ait check --git` stops naming them (feature
  `tracker-hold`; events `integrate` `tracker-broken` / `tracker-ok`).
  A build starts only once ait's needs and a parent's children are done,
  and two plain give-backs in a row go to the owner (feature
  `start-checks-dependencies`, event `build` `gave-back`). A batch red only
  on known-flaky tests is gated once more instead of split (feature
  `flake-regate`, event `batch` `flake-regate`), and a red only on
  known-flaky tests is never charged, even when it repeats on one commit.
  A test process crash code at a memory peak is the machine's (feature
  `crash-at-peak`).
- **2026-12-20, api 1**: the gate's environment is told apart
  from the changes (feature `environment-hold`). When a red fails the same
  way as a recent red of another issue, main is gated afresh; if main's
  tree passed before and now fails, every gate waits (`waiting`, reason
  `the gate's environment is broken ...`), nobody is charged, one standing
  `gate` alarm is raised, and main is gated again every 15 minutes
  (doubling to 60) until it passes (`integrate env-ok`). A red with no
  failed test whose output says tests did not run is class
  `environment`. A green gate's record is dropped once main moves on or
  the issue is gated again, so it never counts as stalled. Proof rules
  come first (feature `proof-rules-first`): an issue whose criterion only
  a failing test could prove is blocked before its first build (event
  `build` `unprovable`), a plan with such a child is not filed, and
  triage advice that trades a test a criterion must keep for other proof
  goes to the owner. The tick no longer checks out worktrees (feature
  `worker-prepares`): each job's worker does, before its engine starts,
  and removes a scratch worktree after it; a job it could not prepare
  keeps `prepare_error` and is lost to aiq, never charged. A slow half in
  `logs/run.log` names its steps of 30 s or more in `over_budget`.
  A framed issue's children need what their parent needs (feature
  `frame-inherits-needs`). "Landed on main" is git's answer (feature
  `landed-on-main`): waits settle only then, and each published issue
  gets a `landed on main: yes (<sha>)` note. A blocked issue's `wake: <ID>
  done` is checked on every scheduling pass (feature `wakes-rechecked`,
  row `woken`, event `wake`); a stall line names a protected-path hold.
  A rework is "no progress" only when it made no new commit, wrote no
  note of its own and was not told to resubmit unchanged (feature
  `progress-counts-notes`). Without `test_keys`, a cited test no green
  gate passed and whose name the tree never writes goes back at submit
  (feature `submit-key-check`, setting `submit_key_check`, default `on`).
  Each failed build keeps one cause (`fail_cause`, `fail_why` in its job
  data) and `aiq stats` gains `failures`, by cause and, for refusals, by
  issue prefix (feature `failure-causes`). While main is red, the next
  free slot is kept for its fix (feature `red-main-slot`). A local gate
  is told how long aiq waited for memory (`AIQ_GATE_WAITED_MS`,
  `AIQ_GATE_NEED_MB`), its run folder says so (`memory-wait.txt`), and its `gate`
  event keeps `waited_ms` and `memory_mb`; `aiq stats` gains `gates`
  (feature `gate-wait-recorded`). A failed review whose findings are all
  comments or docs gets one more automatic round, once per issue (feature
  `comment-only-round`, setting `review_comment_round`).
- **2026-12-17, api 1**: an older aiq restarts on a newer
  aiq.db (feature `newer-db-restart`). `aiq run` and `aiq serve` that meet
  an aiq.db newer than they know restart on their exe file when it knows
  that schema. With nothing newer, `aiq run` exits `CONFIG` (exit 2) after
  one `logs/run.log` record (`project` `*`, `half` `run`, `pass.error`),
  also when it meets it at start. A worker relaying a job to an agent
  exits without recording a verdict when aiq.db moves on under it.
- **2026-12-16, api 1**: Codex's real model (feature
  `codex-session-model`). A Codex job's `engine_result.model` is the model
  Codex's own session file names for its thread (the last `turn_context`
  in `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-*-<thread id>.jsonl`;
  `CODEX_HOME` defaults to `.codex` in the user's home folder), absent
  when that file is not found. Money is priced by that model first, and by
  the job's own `model` only when it is absent: a price for a tier's word
  such as `default` no longer prices a job whose model is known, which is
  then counted in `unpriced_jobs` until its model has a price. The job
  page's `model` and the Agents page's `model` show it too.
- **2026-12-17, api 1**: on Windows aiq reads the process list itself
  (feature `machine-probe`): job liveness, the gate hang check and the top
  memory users at a peak no longer start `tasklist` or PowerShell. A gate
  whose process tree holds a process aiq cannot read is never called hung.
  Top memory names stay without `.exe`. The machine sample (memory,
  commit, CPU, free disk) and the UTC offset for peak hours are read
  inside aiq too, with the same fields and units; a reading Windows
  refuses is `null`, never 0. Windows `cpu` is now the average since the
  last sample (the first one after a start is `null`), not an instant
  reading (`null` on a machine with 64 or more logical processors in a
  group, where Windows may count only part of the machine), and the UTC
  offset is read at every check instead of hourly.
  A wait or report whose memory reading is missing says "memory in use is
  unknown" instead of 0%.
- **2026-12-17, api 1**: config key `gate_commit_floor_mb` (feature
  `gate-commit-floor`, default 2048): the free commit (MB) under which
  memory counts as full, which was fixed at 2 GB.
- **2026-12-17, api 1**: a project says when a red is its machine's
  (feature `machine-red-report`). A gate may write `environment.txt` in
  `GATE_RESULTS_DIR`; its first non-empty line (control characters taken
  out, at most 200 characters) makes the red class `environment`, before
  any other class but a hang: not charged, gated again; reason `the gate
  reported a machine fault: <why>`. New config key `environment_words`:
  comma-separated words matched, in lower case, in the failing step and
  its first errors, next to aiq's own list, which is unchanged.
- **2026-12-17, api 1**: aiq.db schema 4 (feature `test-keys-once`). The
  tests a gate passed are stored as ids into a new `test_keys` table
  instead of the whole list per gate (one project's 8,100 test names per
  gate made aiq.db 245 MB). `aiq run` converts older rows 10 a minute,
  each in its own short write; rows of either form read the same. The
  file does not shrink by itself: SQLite reuses the freed room. An older
  aiq refuses to install over schema 4.
- **2026-12-17, api 1**: the local dashboard checks the Host header
  (feature `local-host-check`). A request to the 127.0.0.1 listener whose
  Host is not `127.0.0.1`, `localhost` or `[::1]` (with no port or the
  dashboard's own), or that has no Host or more than one, gets `421
  Misdirected Request` and nothing else. The LAN listener is unchanged.
- **2026-12-17, api 1**: a slow tick says where its time went (feature
  `tick-steps`). A half of an `aiq run` tick that took 10 s or more is
  written to `run.log` even when it did nothing, with `ms` and `took_ms`:
  milliseconds per step (`queue`, `integrate`, `dispatch`, each job kind,
  each sweep, ...) and per program aiq waited on (`spawn:git`,
  `spawn:ait`), the 15 longest. Samples gain `tick_steps`, the slowest
  half since the last sample. The Machines page lists the slowest of
  those (10 s or more, up to 20) with their five longest steps.
- **2026-12-17, api 1**: a red that repeats on the same change is the
  change's (feature `reproduced-red`). A red that would be a suspect or a
  memory-peak red, and fails exactly the set of tests an earlier real run
  (alone or in a batch) failed on the same issue at the same commit, is
  charged at once: cause `gate-red`, reason `the same tests failed again on
  the same commit of <id> (<tests>): ...`.
- **2026-12-16, api 1**: broken tests (feature `broken-tests`). New config
  keys `broken_test_window` (10) and `broken_test_fails` (5, 0 is off). A
  red whose every failed test failed at least `broken_test_fails` of the
  project's last `broken_test_window` real gate runs, on two runs that
  share no issue, gets gate event `class` `broken`: its issue row is
  `waiting`, cause `gate-environment`, reason `<tests> fails most of this
  project's gates: the gate's to fix, not <id>'s (Waits on me); not
  charged; ...`. New events `gate` `broken-test` (`test`, `fails`, `runs`)
  and `gate` `broken-test-cleared` (`test`), and a Waits on me item, kind
  `Broken test`, `title` the test.
- **2026-12-16, api 1**: the ait aiq ships (feature `bundled-ait`).
  `aiq version --json` gains `ait` (a release tag). `ait_from` may be
  `bundled`: a project with no registry pin, config `ait` or `AIT_EXE` uses
  the ait aiq ships (fetched into `<AIQ_HOME>/ait/<tag>/`) before `ait` on
  PATH. New events `ait` `switched` (`from`, `to`, `backup`) and `ait`
  `switch-refused` (`reason`). `aiq project add --ait bundled` pins the
  ait aiq ships over the config and `AIT_EXE`. A project's ait older than
  the one aiq ships is a `status` warning and a Waits on me item, kind `Old
  ait`.
- **2026-12-16, api 1**: a tracker that times out is backed off
  (feature `ait-backoff`). New error code `AIT_BACKOFF`: after a routine
  ait call times out, the project's ait is not asked for 10 minutes,
  doubling while it keeps timing out, at most 2 hours; `aiq tick` answers
  `AIT_BACKOFF` and both halves of the project's pass are skipped. Waits
  on me shows one item, kind `Tracker not answering`, and nothing else for
  that project meanwhile. A project with `workers = 0` and no open job is
  and no agent PC serving it is now scheduled only when its 30-minute sweep
  is due.
- **2026-12-16, api 1**: a local gate waits for memory only
  while aiq's own jobs run on this PC (of any project, not on an agent).
  With none running it starts at once, and a `gate` `memory-start` event
  says why (`reason`: `the gate started at <reading>: nothing else of
  aiq's runs on this PC, so waiting would not free memory`). The event is
  now written when the gate starts (its job row exists, or the canary
  runs), not when it is admitted. The waiting reason reads `<reading>
  (gate_memory_start = M); the gate waits for headroom while N of aiq's
  jobs run on this PC (it starts once they end, or after 30 minutes)`.
  Builds also yield to a gate between its admission and its start, and to
  a running gate canary. A batch's `batch` `split` event is written once
  per tree, not again on each tick that replays its cached red.
- **2026-12-16, api 1**: the planner picks the review tier
  (feature `planner-review-tier`). A planner's `child:` line may end with
  `| review: <tier>`; aiq files a known tier as the child's ait `reviewer`
  (`ait add --reviewer`), and its review runs on that tier.
- **2026-12-16, api 1**: effort per tier (feature `effort-per-tier`).
  New keys `effort.<tier>` (`light`, `standard`, `deep`, `frame`, `triage`
  and any `tier.<name>`): `low`, `medium` (default), `high`, `xhigh`, `max`
  or `engine`. A bad value is a config error (exit code of a config error,
  NEXT names the key). Every job's data gains `effort` (the level),
  `effort_how` (`command`, `env`, `arg`, `unset` or `engine`),
  `effort_tier` and `effort_sent` (the value the engine got, or null); its
  started event gains `effort`. `aiq status` warnings name a tier whose
  engine takes no effort from aiq. The Agents page table gains an Effort
  column (jobs from before show none), and so does the Builders job table.
- **2026-12-16, api 1**: Codex usage (feature `codex-usage`). A job whose
  engine log is `codex exec --json` output records its tokens and
  `engine_result` as a Claude job does: `usage` in the same four keys
  (Codex's `input_tokens` less its cached and cache-written tokens as
  `input_tokens`, `cached_input_tokens` as `cache_read_input_tokens`,
  `cache_write_input_tokens` as `cache_creation_input_tokens`,
  `output_tokens` with reasoning), `engine` `codex`, `session_id` the thread
  id, `stretches` the turns that ended, `complete`, `result` and `is_error`
  (a `turn.failed` or `error` line's message), and `terminal_reason`
  `prompt_too_long` when Codex ran out of context. Usage is known only once
  a turn ends: a run stopped before has none (unknown, not zero). The
  numbers (`aiq stats`, the Measures page) gain `unpriced_jobs`: jobs that
  used tokens but have no price and no engine figure.
- **2026-12-16, api 1**: a review that ends the way an earlier
  review of the same submission did (the last with that kind of end: no
  verdict, a verdict aiq cannot use, or no fewer files left unread), when
  no read round can supply a new file, across an owner's release too, is
  `blocked` at once with the new reason `review ended the same way twice:
  <why> wake: owner` (row `blocked`, event `verify` `blocked` with `repeat:
  true`); triage treats it like `review stopped twice`. Triage whose
  `tier.triage` model built or reviewed the issue now runs on `tier.deep`'s
  or `tier.standard`'s model instead of being `skipped`; the skip reason now
  names all three tiers, and the `triage` `started` event gains `tier`,
  `engine` and `model`. Feature `same-end-stops`. A scheduling pass
  answers its plain lists from one `ait list --all` (no longer from one
  ait call each), and a project with `workers = 0` and no open job is
  swept once every 30 minutes (its `aiq tick` rows show sweeps only then).
  Feature `one-list-per-pass`. Gate admission (feature `gate-admission`):
  a local gate also waits while free commit is under what the last 10
  local gates used plus 2 GB (reason `N GB of commit free, and gates here
  have needed M GB ...`); while a local gate runs or waits for headroom no
  new build starts (worker row `idle`, reason `a gate is running on this
  PC; ...` or `a gate on this PC waits for memory headroom; ...`), which
  replaces the build reason `(a gate is running: limit N)`. A local gate's
  red whose samples show a peak is class `environment` (reason `the gate
  ran through a memory peak (<reading>): the machine's, not the change's
  (once per submission)`) whatever its output, once per tip, for a single
  issue's gate whose failed tests (if any) all pass on main; this replaces
  the timeouts-only rule (`its only failures were timeouts ...`). The
  pending retry kept under `envred:<issue>` gains `peak` (true once that
  tip's free retry is spent).
  "Where the time went" (the Bridge's `last24.split.parts` and the
  Builders page's table): each part keeps `name`, `ms` and `pct` and gains
  `job_ms` (one of the item's own build, review or gate runs was running)
  and `other_ms` (the rest of `ms`); the table gains the columns "A job of
  the item ran" and "Other elapsed" and says its totals are item-hours.
  A ready issue refused back to ready since its last build start now
  starts before newer ready issues whatever its claim. Check proofs
  (feature `check-proof`): config keys `check.<name>`; a criterion's
  evidence may cite `check:<name>`; a submit whose cited check fails is
  sent back with `it stopped before its criteria were proven: check <name>
  failed: <last lines>`, and one citing an unknown name with `criterion <n>
  cites check:<name>, which the config does not name; NEXT: ...`; new
  events `check` `passed`/`failed`/`error` (`name`, `tip`, `reason`); the
  "names no proof" refusal now lists `check:`.
- **2026-12-15, api 1**: briefs that cannot fit the engine
  (feature `brief-fits`). New keys `context_tokens` (default 1000000,
  `context_tokens.<model>` per model) and `context_margin_tokens` (default
  150000). A job whose brief, counted at one token per two bytes, is over
  the context less the margin is never started (on an agent PC too, as that
  PC writes the brief), and one the engine refused as too long
  (`terminal_reason` `prompt_too_long`) is treated alike: the job ends in
  state `unfit`, and before any collector reads it its issue is parked as an
  aiq fault, `aiq fault: its <kind> job <n> was not run: not started: its
  brief (<size>, about <n> tokens) does not fit the engine's context ...;
  not charged to the work. NEXT: ...`, event `parked` with `unfit: true`.
  A review's deleted files are listed by name under
  "Files deleted", never shown and never in its list to read. A review
  round that left files unread is run again with as many of their diffs as
  fit (reason `...; reviewed again with the diff of <n> of them in the
  brief ...` when not all fit), while it supplies a file no earlier round
  did, within one submission (a new tip starts over); only diffs the brief
  showed whole count as read (`supplied`; `supply_asked` is what was asked
  for); when none fits, the review is `blocked` with `review stopped: ...;
  the brief with the unread files' diff (...) does not fit the reviewer's
  context ... wake: owner`. A job's `why` adds the engine's own error text
  (`the engine exited with code 1; engine said: Prompt is too long ...`, at
  most 200 characters) when its last result is an error; what follows
  `; engine said: ` never classifies a reason.
- **2026-12-14, api 1**: `aiq approve <ID>` is enough on its own
  to start an issue (feature `approve-starts`). An issue with the owner's
  go in aiq (its own or its direct parent's) is built when ready and
  planned when idea or planned, even when ait's approvals file does not
  cover it; every other check stays. Uncovered tooling work without the go
  gets the `tooling` `waiting` event and is listed under `Tooling to
  approve`; agent ideas nobody promoted are not. `aiq approve` and the
  `approve` action answer `then` (`build`, `plan`, `waits`, `none`),
  `waits_for` (list of reasons) and `text`. The touch for an approval is
  counted as `approve` (was `approve tooling`).

- **2026-12-14, api 1**: every Over time chart object
  (`charts` on the Bridge, `series` on `page/gate`, `page/machines` and
  `page/cost`) gains `edges_ms` (one more than its values: value i covers
  `edges_ms[i]` to `edges_ms[i+1]`; the first and last may be partial),
  `step_ms` and `utc_days` (buckets are UTC days). A value is `null` when
  its bucket was not measured (a machine reading, minutes per landed
  issue with nothing landed); totals stay `0`. Machines series names are
  back to `CPU`, `memory %`, `commit %`, `worker processes` and `tick ms`,
  with a display `label`; each is the highest reading per 15 minutes (24
  h), hour (7 days) or six hours (30 days), by the samples' own times.
  CPU's `unit` is `%` on Windows, `load` elsewhere; worker processes are
  `jobs`. Cost tokens are per hour for 24 h, else per UTC day, quiet ones
  included, by each job's start. Gate units: `min`, and `min/issue` for
  minutes per landed issue. Bridge `waiting` is in `items`.
- **2026-12-14, api 1**: every Over time series (Bridge
  `charts`, `page/gate`, `page/machines`, `page/cost`) gains `unit`
  (`builders`, `issues`, `share`, `min`, `%`, `processes`, `ms`,
  `tokens`), and the Gate, Machines and Cost series objects gain
  `from_ms`/`to_ms` so the page can draw a time axis. Machines series
  are renamed `memory`, `commit` and `tick` (were `memory %`, `commit %`,
  `tick ms`; restored by the entry above). `page/gate` buckets its chart
  by hour when the window is two days or less (the series' `step_ms`);
  its per-day table is unchanged. A project
  added again under a new name shows under that name at once (the
  dashboard re-reads the registry on every request).
- **2026-12-14, api 1**: tooling work waits for the owner's go.
  New config key `tooling_label` (default `tooling`; empty or `off`: off).
  An issue with that label, or whose title, body or criteria name a path a
  protected glob matches (or a root file a glob names exactly), is not
  built, planned or started with `aiq start` until the owner's go: `aiq
  approve <ID>` (new command; answer `{"issue", "approved": true,
  "already", "matched"}`; refused inside a worker; dashboard action
  `approve`), a delegation of it, or its parent's go. The go also counts
  as the owner's promotion of agent work. Work aiq built before, and aiq's
  own filings, never wait. The tick row is `skipped` with `tooling work
  waits for the owner's go (<why>). NEXT: aiq approve <ID>`; `aiq start`
  answers `REFUSED`. `ait next` is read 100 deep (was 20). Events:
  `tooling` `waiting` (`why`, once per issue) and `owner` `approved` (once);
  touches count `approve tooling`. Waits on me gains the kind `Tooling to
  approve` (`approve`, `drop`; `waiting_since_ms`); the idle alarm does
  not count these issues as ready work. Children and ideas aiq files that
  name a protected path get the label. Planning and retro jobs may write
  `aiq: <title> | <why>`: `points` items with `kind: "aiq"` and options
  `point_noted`, `point_later`, `point_drop` (`point_file` refuses them);
  `points.noted` lists the last 10 noted. A planning job that writes only
  `aiq:` lines notes its parent `framed into no issue ...` (row and event
  `frame` `proposed`) instead of blocking it; a retro with only `aiq:`
  lines ends `ok`, and a retro files at most five proposals of both kinds
  (`retro` `filed` gains `aiq`). A gate may write `flaky-tests.txt` (tests
  its own retry passed): the `gate` event's `gate_flaky` and the Gate
  page's table "Passed on the gate's own retry", reporting only. Features
  `tooling-approval`, `gate-flaky-file`.
- **2026-12-14, api 1 (earlier)**: one job's error is that job's: the
  other jobs of its kind are read in the same tick, and a job ends only
  once its outcome is written. Parking only blocks the job's own work: an
  issue that is done, dropped or held by another session gets row and
  event `ended` (the job ends, the issue is left); a park ait refuses or
  does not show writes `<kind>`/`park-failed` and the job stays open. The
  tick's sweeps and starts are isolated steps (`error` rows with `kind`
  naming the step, e.g. `claims`, `evidence-start`, `delegate-start`); a
  delegation whose issue ait no longer has is row `gone` and leaves the
  queue. ait limits: `--ran` 500 bytes and `--body` 1,000,000 bytes (were
  counted as characters / not fitted); `criteria --add` fitted per line;
  evidence keys are never cut (a bare `review:` is kept, the mark is `;
  aiq cut the rest (over ait's 500 characters)`); evidence whose keys do
  not fit fails the evidence job, and a re-point that would not fit or not
  read back as the passed tests holds the issue. An error once a job began
  writing its outcome (`data.writing`) parks at once. Per-issue `error`
  rows from starts and sweeps carry `issue` and `kind` (`review-start`,
  `evidence-start`, `build-start`, `claims`, `orphan-claims`,
  `stale-claims`); a failed integration is an `integration` error row in
  `issues` (with `main` null) and scheduling still runs.
- **2026-12-14, api 1**: an error while one finished job is read
  no longer ends `aiq tick`: its `workers` row is `error` (`issue`, `kind`,
  `job`, `reason`), an `error`/`error` event gains `step` and `retryable`,
  and the second error that is not retryable on the same job ends it
  (`data.collect_errors`, `data.aiq_error`) with row `parked` and event
  `<kind>`/`parked` (`job`, `reason`, `blocked`); its issue is `blocked`
  with an `aiq fault: aiq could not finish its <kind> job ...` reason.
  Texts aiq writes to ait are fitted to ait's limits (title 300; evidence,
  criterion and `--ran` 500 characters). Features `isolated-collect` and
  `ait-limits`.

- **2026-12-14, api 1**: exact test names with `test_keys`. When
  a project sets `test_keys`, aiq runs it at submit in the build's folder;
  a cited `test:` key that is not a printed name, a printed name without a
  row's arguments, or the whole class of one is refused before review
  and gate (`criterion <n>: test:<key> is not a name `test_keys` printed;
  names like it: ...`). A listing that fails, runs over 10 minutes (or
  the gate's limit) or prints nothing refuses nothing and writes a
  `test_keys` `failed` event (`why`, `stderr`: its last error line). After
  the gate the same exact rule holds against its passed list, and for
  reusing a cached gate: no re-point, and a name mismatch goes back to the
  builder (`finish refused [evidence-keys]`) instead of to an evidence job.
  For every project, a criterion whose test did not hold must cite a test
  again: a later submit that cites none there is refused (`criteria <n>
  cited a test that did not hold and now cite none; ...`), and an evidence
  job whose line does that sends the issue back (`an evidence job took the
  test proof off criteria ...`) and writes nothing. An evidence job whose
  issue was submitted again writes nothing and refuses nothing. Feature
  `exact-test-keys`.

- **2026-12-14, api 1**: a job's tokens are the whole job. A
  session that pauses and wakes writes one `result` per stretch; `tokens_in`
  and `tokens_out` now add every stretch and any requests after the last
  one (a stopped job), where they held only the last stretch. A job's
  `engine_result.usage` is that whole-job split; `engine_result` gains
  `stretches` (results in the log), `complete` (false when requests
  followed the last result) and `last_result_usage` (the engine's last
  figure as written). A job stopped after its last result is priced from
  its whole usage, or its money is unknown when no price matches. Older
  jobs are counted again from their logs (`engine_result.recounted`); one
  whose log is gone keeps its figure and gains `tokens_partial: true`. The
  token ceiling's median now counts first builds stopped at the ceiling as
  needing at least what they read; when they leave it unknown, the stop
  reason names `the last known ceiling (<n> of the last first builds were
  stopped at the ceiling, so the median is not known)`. A build job's data
  gains `work_why`: the refusal or hold its work came back for, kept
  through later stops until a newer one. `build` events `resumed`,
  `advised` and `blocked` for a stop charged to the work gain `charged:
  true`; the count of them since the issue's last submit, block or owner
  action decides "stopped twice". New block reason `build stopped again
  after triage's retry: <why> wake: owner`. Feature `whole-job-tokens`.
  A build stopped at its time limit continues once for 30 minutes only if
  it made commits of its own in that run: new `build` event `continued`
  (`job`, `reason`, `commits`, `charged`), and a build job's data gains
  `start_tip`. New block reasons `stopped at the time limit (N min) with no
  commits; it was: <summary> wake: owner` and `build stopped at the time
  limit again after its 30-minute continuation: <why> wake: owner`.
  Feature `timeout-resume`. New optional config key `gate_memory_start`
  (75, 0 is off): a gate on this PC waits for memory headroom; its
  members' rows are `waiting` with the reason `memory in use is N%
  (gate_memory_start = M); the gate waits for headroom (it starts anyway
  after 30 minutes)`, and after 30 minutes a `gate` `memory-start` event
  (`waited_min`, `reason`) says it started anyway. Machine samples gain
  `commit` (% of commit in use) and `commit_free_mb` (null where commit is
  no limit); under 2048 MB free counts as full for `memory_hold` too, whose
  reason may now read `(a gate is running: limit N)`. The Machines page
  gains a Commit card and a `commit %` series. A machine sample taken at
  90% memory or more (at most once per 10 minutes) gains `top`: `[{name,
  count, mb}]`, the 15 process names using the most memory; the Machines
  page shows the last one as a table. Feature `gate-memory-hold`. A red
  gate on this PC whose failing step's only failures are timeouts
  (`Timeout expired`, `The wait operation timed out`, `timed out after`,
  `operation timed out`; no other exception, no assertion quoting one),
  while memory reached 95% or commit free fell under 2048 MB (from a
  minute before the gate to a minute after), is class `environment` with
  the reason `its only failures were timeouts ("<line>") while <reading>:
  suspected the machine, not the change` (cause `gate-environment`, not
  charged). Feature `timeout-peak`.

- **2026-12-13, api 1**: `review_rounds` defaults to 2: the
  second failed review of an issue (since the owner last answered) blocks
  it for the owner, and triage jobs never take that block. A review
  verdict may carry `followup: <where> | <what>` lines, which never fail
  the change. They, and a passing
  verdict's findings, become review points (event `review` `point`:
  `point`, `parent`, `review`); the `verify` `passed` and `failed` events
  and the `passed` row gain `followups` and `points` (how many). `GET
  /api/<p>/waits` gains `points`: `{"waiting": n}` and, when n > 0, the
  oldest point (`n`, `id`, `point`, `at_ms`, `headline`, `options`). New
  actions `point_file`, `point_later` and `point_drop` (`id`: the point's
  number); `point_file` answers `{"point", "state": "filed", "issue"}` and
  files an `idea` discovered from the reviewed issue; each answer is an
  `owner` event `point-filed`, `point-later` or `point-dropped`; error
  `NOT_FOUND` for a point not waiting. A verdict of `fail` with only `followup:` lines is no verdict (the review runs again). A planning job's `answer: ... (frame job <n>)` no longer restarts the count of refusals. An evidence job whose issue was submitted again meanwhile writes nothing (row and event `stale`). An `evidence` `repointed` event gains `review_kept`:
  aiq's own re-point of the reviewed commit that only moved criteria off
  `review:`/`file:` proof keeps the review. Feature `review-followups`.

- **2026-12-12, api 1 (earlier)**: every build job, not only rework, gets
  `ceiling` (tokens) and `ceiling_why` in its data (unless the new key
  `first_build_ceiling` is `off` for a first build), also when it runs on
  an agent, and a job stopped there ends with `why` `stopped at the token
  ceiling: ...` (older jobs keep `stopped at the rework ceiling: ...`; both
  count in `at_ceiling`). A job the watchdog stopped before the engine's
  final `result` gets `tokens_in`/`tokens_out` from what it counted. The `flaky` item
  under `needs_you` counted an issue only once its suspect (or known-flake)
  red passed its retry on the same commit. A red that repeats on the
  retry is the branch's and is never counted.
  Since 2026-12-13 the `flaky` item under `needs_you` is gone altogether:
  a confirmed pair (a retry of the same issue, tip and tree that passed
  the failed tests) writes an event `flake` `confirmed` (`tests`,
  `red_job`, `green_job`, `tree`) and shows in a new Gate page table
  `Confirmed flaky tests`. `flaky_issues` and `flaky_notice_days` are no
  longer used. A red's class `flake` and `suspect` retries are gated alone.
  `aiq status --json` gains `cleanup` (`[{"what", "issue", "why"}]`, the
  last 24 hours: `worktree kept`, `branch kept`, `claim released`). A tick gives up a
  stale claim of an aiq worker session that no job holds (an `issues` row
  `released`; event `claim` `released` with `stale: true`, `job`,
  `reason`) and removes leftover `frame-`, `verify-`, `evidence-`,
  `recheck-`, `triage-` and `task-` worktrees that hold no work (row
  `cleaned`; event `cleanup` `removed`, `kept` or `branch-kept`). After a
  landing, a checkout of the task branch outside aiq's folder is removed
  only when it holds no work (else a `cleanup` `kept` event). `aiq release <ID> --as <s>` accepts a
  stale claim held by `s`.

- **2026-12-08, api 1 (earlier)**: frame jobs file their children with
  `--group auto` on an ait that has `group-auto` (on an older ait, once more
  in the newest group with room after `GROUP_FULL`), as reviews already
  did, and file them `planned`, moving them to `ready` once all children
  and links are in. A plan whose filing fails no longer stops the tick or
  gets planned again: the children filed so far are dropped, the issue is
  blocked for the owner (frame row `blocked`, or the new row state
  `not_filed` when the block itself failed), and a new event `frame`
  `not_filed` (`job`, `reason`, `code`, `dropped`, `version`) is written.
  Idle planning skips such an issue until its ait `version` changes, and
  no longer counts dropped children as framing it.

- **2026-12-08, api 1 (earlier)**: a gate may write `test-times.txt`
  (`<key><TAB><seconds>` per line) in `GATE_RESULTS_DIR`. A `gate` `green`
  or `red` event gains `holdout_seconds` (when a holdout ran) and, when
  the gate or holdout reported times, `tests_timed`, `test_seconds` and
  `slowest` (`[[key, seconds]]`, the 20 slowest, holdout keys as
  `holdout:<key>`). A passing holdout's time now counts in the run's
  `seconds` (it used to count only when it failed), and a holdout aiq
  stopped keeps that reason (hung or timed out) instead of exit 1. The
  `gate` page's cards, series and tables change (see docs/COMMANDS.md);
  its runs table shows a cache hit as `cached`, no longer as red. The
  Cost page's per-issue gate minutes keep fractions of a batch run's
  share. Feature `gate-times`.

- **2026-12-07, api 1 (earlier)**: a red gate whose failing lines name a
  path the change touched is class `branch` (never `suspect` or `flake`):
  charged at once, no extra gate, and not compared for a main-red probe.
  The `flaky` item under `needs_you` needs the same failure text (first
  error lines, numbers that start a word folded) on `flaky_issues`
  different issues, not only the same test. The notice is kept under a new
  kv key, so a notice raised by aiq 0.8.3 or older is no longer shown.

- **2026-12-06, api 1 (earlier)**: a red gate's reason (`gate red at
  <step>: <first error>`, the `gate`/`red` event's `errors`) no longer
  takes a line that reports a pass, and `0 errors` no longer counts as an
  error while `10 errors` and `N failed` (N above zero) do. When the
  failing step's block has no error line, the first error is the block's
  last line before the step table. A `=== <step>: FAIL` header alone names
  the step. A red whose reason changed this way can count once more as a
  new failure rather than a repeat.

- **2026-12-05, api 1 (earlier)**: one aiq per PC. `run`, `serve`, `agent`
  and `update` (not `--check`) from a copy other than the one recorded in
  `AIQ_HOME/installed`, or from a copy inside a registered project, answer
  `REFUSED` (exit 4) with `next` naming the recorded aiq. `aiq run` writes
  `AIQ_HOME/run.json` (`version`, `exe`, `pid`, `started_ms`) and restarts
  when its exe file is replaced; `aiq serve` restarts on the same port. The
  `run` object of `aiq status --json` and of the Bridge gains `aiq`
  (`this`, `run`, `installed`, `update_waiting`, `alarm`); status text
  gains the line `AIQ VERSION: ...`. `features` gains `one-copy` and
  `follow-exe`.

- **2026-12-05, api 1 (earlier)**: reds the machine caused. A red gate
  whose failing step's output says the runtime or the OS ran out of memory
  is class `environment` (cause `gate-environment`, not charged). A gate
  stopped at `gate_timeout_minutes` with no failing step or test named is
  class `timeout`: the first time on a merged commit, row `waiting` with
  cause `gate-timeout` and event `integrate`/`waiting` (cause
  `gate-timeout`), not charged; the second time, charged with a reason
  starting `the gate ran out of time twice on the same commit`. New
  optional config key `memory_hold` (85, 0 is off): a new build-hold reason
  `memory in use is N% (memory_hold = M); no new build starts until it
  drops`, in the tick's idle row and `aiq status`. The machine sample no
  longer has `worktrees_mb` (the walk over the worktrees could stall the
  sampler for 40 minutes), and the Bridge's Worktrees tile is gone. An
  agent's `check` answer gains `hung`. `features` gains `memory-hold` and
  `gate-timeout-retry`.

- **2026-12-05, api 1 (earlier)**: new config keys `stop_advice`,
  `stop_retries` and `idle_alarm_minutes`. New event `build`/`advised` (a
  build stopped twice started once more in a fresh session with the
  advice). New worker row state `note` (a reason, no issue: builds start
  although ait's review lane is full, because it holds only queued or held
  work), and a ready issue with an open question is a `skipped` row.
  `aiq status --json` `needs_you` may hold an entry of kind `idle`; Waits
  on me may hold an item of kind `Idle with ready work`. Feature
  `idle-reasons`.

- **2026-12-05, api 1 (earlier)**: a green gate's outcome is always
  written down. New events `integrate`/`waiting`, `error` and `parked`
  (`reason`, `next`, `merge`, `tries`) and `publish`/`queued` (`reason`,
  `merge`, `verdict`: the queue's answer) for members of a green gate,
  each written once while it stays the same; `owner`/`unparked`. Every
  `publish`/`published` event now comes from the merge found on main and
  carries `merge`, `batch` (members published together) and `by` (`gate`,
  `tick` or `land`), also for a merge the owner lands with `aiq land`.
  Integration rows gain the state `parked` (with `next`). New optional
  config key `publish_retries` (2). New command `aiq unpark <ID>` and
  action `unpark`; Waits on me gains the item kind `Parked publish`; the
  aiq errors tile counts parked issues. `AIQ_HOME/logs/run.log` keeps
  `aiq run`'s rows. `features` gains `publish-record`.

- **2026-12-05, api 1 (earlier)**: triage. New optional config keys
  `triage_jobs` (default `off`), `triage_max` (2), `tier.triage`
  (`claude:opus`), `timeout.triage` (15) and `budget.triage` (300000);
  `skills.triage` is a valid key. New job kind `triage` and its rows
  (`kind: "triage"`, states `started`, `triaging`, `skipped`, `lost`,
  `stale`, `owner`, `applied`, with `action`). New events `triage`/
  `started`, `skipped`, `stale`, `owner`, `applied`, `regate`, and
  `owner`/`overruled`. `/api/<p>/waits` gains `decided` (`[{"id", "job",
  "at_ms", "action", "headline", "facts", "to", "change", "options",
  "cmd"}]`), `suggest` (`[{"id", "at_ms", "line", "from"}]`) and
  `triage` (bool); an item triage left with the owner gains the fact
  `aiq's triage`. New action `overrule` (`id`: the triage job's number;
  `NOT_FOUND`, `REFUSED` when already overruled, `BUSY` while a worker
  holds the issue). `features` gains `triage-jobs`.

- **2026-12-05, api 1 (earlier)**: Waits on me lists a `Protected path`
  item only while integration would still hold the change (an allowed one
  leaves at once; one aiq cannot check again stays, its `change` saying
  why). A Work row's `will` may read `allowed past its protected path: the
  next gate takes it`. `bridge` and `bridge_core` gain `owner_touches`:
  `total`, `published`, `per_publish` (null when nothing was published),
  `by_cause` (`cause`, `n`) and `unmeasured`. Feature `owner-touches`.

- **2026-12-05, api 1 (earlier)**: new optional config key
  `fault_retries` (default 2). A build or review whose worker vanished
  gets `data.aiq_error` and an `aiq-error` event (`verify`/`aiq-error` is
  new) and is restarted uncharged; a job not found once stays `building`
  or `reviewing` (its data gains `gone_seen`) until a second look. New row
  states `parked` (the issue is blocked with a reason starting `aiq
  fault: `) and `lost` (a planning job whose worker vanished). Waits on me
  gains items of kind `aiq fault` with the option action `retry`; the
  `retry` action makes the issue ready and writes an `owner`/`retried`
  event. A review job's data gains `supplied` (files shown whole because
  an earlier run left them unread). A build's "no progress" reason may be
  followed, once per refusal, by an uncharged `resumed` row; a `rework:`
  note lets such a rework through. The loop stop's reason now reads `the
  same <tool> call 3 times with the same answer and no commit`. Feature
  `worker-faults`.

- **2026-12-05, api 1**: a review's verdict file may carry
  `earlier: <id> | holds|fixed|withdrawn` lines; a `verdict:` that is
  neither `pass` nor `fail` is refused as no verdict. A fail naming a
  `<file>:<line>` finding is acted on even when the reviewer left listed
  files unread; a pass still needs every listed file read, now proven by
  the tool results in the engine log (a `diff --git` header with its
  change, or a read of the file). The `verify` `failed` event gains `held`
  (earlier finding ids that still hold) and `unread` (files the fail left
  unread). A review refusal is a repeat only when it upholds an earlier
  finding (its reason then ends `; earlier findings still hold: <ids>`);
  new optional config key `review_rounds` (default 3) bounds failed
  reviews. The review brief gains "The owner's rulings on this issue" and
  batched read commands. Feature `review-findings`.

- **2026-12-04, api 1 (later)**: the dashboard's numbers agree. Money
  counts each run once: the engine reports its session's running total, so
  a resumed session's earlier runs are taken off. `stats` gains
  `new_tokens`, `new_tokens_per_publish`, `cache_read_tokens`, `redone`
  and `until_ms`; `redo_rate` is now `redone` (publishes refused at least
  once before they were published) over publishes, and `escape_rate`
  is capped at 100% like DORA's change failure. A job's
  `engine_result.subagent_tokens` gains `input`, `cache_write` and
  `cache_read` (older jobs get them from their logs). `/api/<p>/job/<n>`
  gains `run_cost_usd`; `cost_usd` stays the engine's own (session)
  figure. `bridge_core` gains `measures_days`; its goal measures compare
  with the window before, not with a window that includes the current one.
  The page `time` answers with the Builders page, which gains the time
  split and idle slot hours. The page `health` (a copy of `gate`) is gone.

- **2026-12-04, api 1 (later)**: criteria evidence may use `file:<path>`
  and `review:` (or `review:<words>`) beside `test:` and `commit:`. The
  `held` reason "no acceptance criterion names a test" is gone; new `held`
  reasons: `criterion <n> names no proof (test:, file:, commit: or
  review:)`, `criterion <n>: file <path> is not added or edited by <ID>'s
  branch` and `criterion <n>'s review proof changed after its review; NEXT:
  resubmit it for review`. A `risk-low` issue whose criteria rely on
  `review:` keeps its review. `aiq run` over the registry starts serving
  projects registered while it runs, with a new event `run` `added`
  (`reason`). A rework that only re-points a cited test the gate could
  not find is no longer "no progress". New features `proof-kinds` and
  `late-projects`.

- **2026-12-04, api 1 (later)**: every config key can be set on the
  dashboard. `/settings` gains `all` and `for_hours`; `bridge` and
  `bridge_core` gain `settings_changed`; the `set` action takes any key aiq
  knows and an optional `for_hours`, refuses a missing or non-text value
  (it used to mean "back to the file"), and over the LAN refuses commands,
  paths, names and network keys (`gate` and `protected_paths` included,
  which the LAN could change before). A `setting` event's data may carry
  `until_ms` (set for a while) or `ended_ms` (a value whose time ended).
  Feature `all-settings`.

- **2026-12-04, api 1 (later)**: new optional config key `recheck` and
  feature `recheck`. A build job's data gains `recheck` (what to run) and
  `recheck_result` (`outcome`: `reproduced`, `green`, `not run` or
  `error`, with `tests`, `still_failing`, `code`, `seconds`, `tip`, `log`,
  `tail`); the `build` `submitted` event gains `recheck` (the outcome or
  null). A reproduced recheck shows as a `resumed` (or `blocked`) row
  whose reason starts `the recheck on the rework merged with main still
  fails`.

- **2026-12-04, api 1 (later)**: a charged red gate is "the same failure"
  (`refuse_blocked_same`) when it fails a test an earlier red failed, or,
  when neither named a test, the same step and first error. The
  `integrate` `refused` event of a red keeps `failed` (every failing test)
  and `tip`. The blocked reason of a repeat adds `the same failure again:
  <tests> failed again; commits gated: <shas>` and, as context, main's
  commits since the branch base.

- **2026-12-04, api 1 (later)**: the brief of a second or later review of
  an issue has the sections "Earlier review rounds", "What the rework
  changed" and "How to judge a re-review". A rework that submits the same
  commit again after the owner's answer gets its own `submitted <sha>`
  note under its new claim, so integration no longer waits on it.

- **2026-12-04, api 1 (later)**: an issue whose own gate went red and was
  charged is gated alone until it goes green; the rest of a batch lands
  without it (gate rows and `pass` lines show it as a batch of one).

- **2026-12-04, api 1 (later)**: new error code `AIT_TIMEOUT` (an ait
  call past its time limit: 120 s for routine calls, none for `backup`,
  `check` or a list with `--all`). Samples gain `took_ms` (per stage),
  `skipped` (stages left out when the sample's 30-second budget ran out)
  and `error`; the machine sample's `worktrees_mb` is measured at most
  every 30 minutes per project.

- **2026-12-04, api 1 (later)**: a job counts as ending on the usage limit
  only when it failed and the engine's own result is the limit error
  (`You've hit your ... limit`, `Claude AI usage limit reached`, or an
  `API Error` with `429`, `rate_limit_error` or `usage_limit_reached`).
  A job that finished, or one whose last usage report alone says
  `rejected`, no longer pauses or opens the breaker; that report still
  holds new launches until its reset. A red gate whose output mentions a
  usage or rate limit is classed `branch`, no longer `environment`.

- **2026-12-04, api 1**: a review never judges a cut diff. The review
  brief shows whole files only, up to `review_diff_lines`, lists every
  other changed file with `git diff <base> <tip> -- "<path>"`, and leaves
  out files matched by the new cfg key `review_skip` or marked
  `linguist-generated`. A verdict whose session never read a listed file
  (checked in the engine log; `read: <path>` verdict lines when the log
  has no tool calls) is refused like a missing verdict (tick row state
  `resumed`, `reason` starting `it never read` or ``its verdict names no
  `read:` line for``); a second time the review is blocked for the owner.
  Verify job data gains `unshown` (the listed files). Feature
  `review-read-check`.
- **2026-12-04, api 1**: aiq's own engine errors and a full review lane.
  A build job whose engine failed before its first turn, or could not find
  the session it was told to resume, keeps `aiq_error` in its data; `tick`
  rows for it are `resumed` (a fresh session at once) or `paused` (after
  a second one, for `aiq_error_pause_minutes`), with event
  `build`/`aiq-error`; such jobs never count toward the breaker. New
  `tick` row state `held` (a finished build waiting for room in review,
  event `build`/`held` once). The Bridge gains the tile `aiq errors`. New
  config keys `stall_tool_minutes` (90), `aiq_error_pause_minutes` (30)
  and `review_lane_hold` (`on`). A worker stopped for no output while a
  tool call runs says `(no progress, with a tool call still running)`.
  Features `aiq-errors`, `review-lane-hold`. New commands `project
  remove <name>` (`{"project", "removed": true}`; `REFUSED` while a job of
  it runs) and `project pause <name> [--reason r]` / `project resume
  <name>` (`{"project", "project_paused"}`); `project list` rows gain
  `paused`, and `status` `paused` reports a paused project. Feature
  `project-remove`.

- **2026-12-03, api 1**: workers stay busy without the owner.
  `aiq delegate` queues instead of starting: its rows are `queued` (with
  why), `waits on you`, `in review` (was `queued`) or `nothing to do`, and
  the answer gains `queue`; it no longer answers `building`, `framing` or
  `busy` (those appear in `tick` rows when a worker starts the job).
  Delegations use `workers`; config key `burst_max`, the `burst` action and
  the `burst_max` fields of the Bridge, `/work` and `/settings` are gone
  (`burst_max` in a config file is accepted and ignored). New config key
  and dashboard setting `frame_when_idle` (default `on`); `frame_jobs` now
  covers only workers' questions. `/work` gains `queue` and `workers`,
  `/settings` gains `frame_when_idle`, `bridge_ait` gains `delegated` and
  `wip_warning`. A claim ait refuses at its WIP limit gives a row `queued`
  instead of an error. Build rows gain `waiting` (a `wait:` note, with
  `on`), event `build`/`waiting`. `allow` answers `{"issue", "tip",
  "paths", "print"}` and a hold after an allow whose protected change
  differs says `it changed since you allowed it`. The Protected path item
  gains `advice` and a fact `aiq's advice`; "Land it" is recommended only
  for a small change that leaves the referee alone, and "Send it back" is
  never recommended. Gate event `class` gains `others` and `suspect`;
  `status` `needs_you` gains kind `flaky`, and Waits on me a "Possibly
  flaky test" item. New config keys `protected_land_lines` (20),
  `flaky_main_gates` (10), `flaky_issues` (2) and `flaky_notice_days` (3).
  New config keys `review_rules`, `review_rules_lines` (200),
  `review_facts`, `review_facts_lines` (100) and `review_facts_seconds`
  (120); a review verdict's `finding:` may use the kind `rules`. Feature
  `review-lenses`. `aiq run` runs integration beside scheduling in each
  project: `--json` prints integration's and scheduling's `pass` lines
  separately (scheduling's only when it has rows, with `issues` and
  `workers`). New config key `gate_hang_minutes` (10); gate event `class`
  gains `hung`. Features `gate-beside-scheduling`, `hung-gate`.
  Features `delegate-queue`, `frame-when-idle`,
  `issue-waits`, `content-allow`, `red-triage`.

- **2026-12-03, api 1**: role skills. New config keys `skills.<kind>`
  (`build`, `verify`, `frame`, `refine`, `retro`, `evidence`; defaults
  `engineering:debug`, `engineering:code-review`,
  `engineering:testing-strategy`, then `none`). A claude worker command
  of a kind with skills gains `Skill` in its `--tools`, `--settings
  {pack}/.aiq-skills/settings.json` and `--plugin-dir
  {pack}/.aiq-skills/plugins`; one of a kind with none gains
  `--disable-slash-commands` and loses `Skill`. A command naming
  `--settings`, `--plugin-dir`, `--disable-slash-commands` or `--bare` is
  left as it is. Briefs gain a `## Skills` section. A named skill not
  found gives an event `skills missing` (`kind`, `skills`). `boot-cost`
  rows gain `kind`, `skills` and `skills_missing`, and a command is also
  measured as each kind whose skills differ (`<key> + skills.<kind>`).
  Feature `role-skills`.
  The start-up alarm compares the start-up before the brief (the first
  request less the brief at a token per two bytes): the `boot` item's
  `reason` now says `... with N tokens before its brief ... (M in all; its
  brief counts for at most B)` and its `tokens` is N; `boot-cost`'s
  `boot_tokens` takes off its one-line brief the same way. A rework brief
  lists each precedent on one line with its landing commit instead of its
  files, and lists a review's findings once.

- **2026-12-02, api 1**: lean workers and costs. Every claude worker
  command gains `--strict-mcp-config` and, when it names no `--tools`,
  `--tools Read,Edit,Write,Bash,Grep,Glob`; `Task`, `Agent` and
  `SendMessage` are taken out of its `--tools` unless the new config key
  `subagents = on`. A build that exits 0 while a subagent it started is
  still working is resumed, not submitted: its `why` (tick row `reason`,
  event `build resumed`) starts `subagent cut off: `; `log <job> --digest`
  gains `subagents_cut` (what each cut-off subagent was doing). The `boot`
  item under `needs_you` no longer counts toward `needs_you_max`;
  `boot-cost` clears it when the largest `engine.*` command measures
  within `boot_budget` (answer field `alarm_cleared`, event `boot cleared`)
  and measures each command as a worker runs it. Money falls back to the
  engine's own reported cost (US dollars) when no price matches. Bridge
  `last24` gains `money` and `money_per_publish`; `/api/<p>/job/<n>`
  gains `cost_usd` and `subagent_tokens_in`. Features `lean-workers` and
  `engine-costs`.

- **2026-12-02, api 1**: test keys. New config key `test_keys`, named in
  the build and rework briefs (without it they show a key from the last
  green gate); feature `test-keys`. A `test:` key that is the class of
  passed tests holds. After a green gate aiq re-points a key whose
  spelling (case and separators aside) matches exactly one passed test:
  note `evidence re-pointed by aiq to the gate's names: ...`, event
  `evidence repointed` with `{"keys", "by": "aiq"}`. Hold reasons for a
  key that did not pass now read `test <key> did not pass in this gate;
  the passed tests named like it: ...` (or `..., and no passed test is
  named like it`). Submit refuses a `test:` key with spaces (`a test key
  has no spaces; ...`). An evidence job that writes nothing, the same
  evidence, or keys that name no passed test no longer blocks the issue:
  it is refused back to its builder with cause `evidence-keys` (tick row
  `{"kind": "evidence", "state": "ready"|"blocked", "reason"}`; event
  `evidence failed` gains `wrote` and `to`); a repeat blocks it. The
  `finish held twice` rule counts holds since the issue's last submission.

- **2026-12-02, api 1**: rework cost and the breaker. `stats` gains
  `build_tokens_by_attempt`. A build job's data gains `session_choice`
  (`{"resume", "why"}`) and, for rework, `ceiling` (tokens); a rework job
  past its ceiling ends with `why` `stopped at the rework ceiling: ...`.
  The ceremony breaker counts wasted jobs (on tickets refused again for
  the same cause) instead of every job, leaves out evidence jobs and
  interrupted jobs, and its reason (in `status`, `idle` and the
  `breaker open` event) ends with what would close it; failure and main-red
  reasons say so too. The bridge's Ceremony tile shows wasted jobs. A tick
  removes task worktrees earlier publishes left (issue row state `cleaned`
  with `worktree`; events `cleanup removed` and `cleanup kept`). An
  evidence job that writes back the same evidence also notes
  `evidence unchanged (job n): ...` on the issue.

- **2026-12-02, api 1**: test evidence matches by name. A `test:` key
  names a passed test when it is that test without its class, with more
  of its namespace, or without a parameterised row's arguments; a key
  that names two classes' tests holds the issue (`held`, reason `test <key>
  is ambiguous: ...`). A held issue's tick row reads `held: <reason>; it
  is gated again once its tip or its evidence changes ...` (was `held as
  before ...`), and its `STALLED: gate wait` line says the same. An
  evidence job that writes back the evidence it had ends `blocked` with
  that reason. git runs with `core.longpaths=true`.

- **2026-12-02, api 1**: several PCs. `aiq agent`, `aiq machines`,
  `aiq migrate`; `GET /api/machines`, `POST /api/machines/migrate` and the
  `/agent/` routes; error codes `UNREACHABLE`, `PROTOCOL`, `AGENT_LOST`
  and `AGENT_FAILED`; config keys `gate_machines` and `agent_needs`;
  feature `machines`. A job row's data may carry `machine`.

- **2026-12-02, api 1**: `aiq project add <path> --ait <program>|off`
  links a project to its ait (stored in `projects.cfg` as `<name>.ait`);
  it wins over the config's `ait`, `AIT_EXE` and PATH. `project add` and
  `project list` gain `ait` and `ait_from`. A relative program path in
  the config's `ait` is from the project's checkout and one in `AIT_EXE`
  from the folder aiq started in, so workers and the gate get it as an
  absolute path. Feature `project-ait`.

- **2026-12-02, api 1**: `aiq serve --lan [--lan-port n] [--bind addr]`
  serves the dashboard to other devices over HTTPS, each signed in with a
  token from the new `aiq remote add|list|remove`; error code
  `UNAUTHORIZED` (HTTP 401); config keys `lan_allow`, `tls_cert`,
  `tls_key`; feature `lan`.

- **2026-12-02, api 1**: a job whose result says `usage_limit_reached`,
  `rate_limit_error` or `429` also counts as ending on the usage limit. A
  test key now also names a file through two or more of its name's dotted
  pieces written together; the no-progress rule is skipped after an
  owner's answer.

- **2026-12-02, api 1**: `status` (`idle`) and dispatch share one check
  of why no build starts, in the same order (pause, peak hours, the plan
  usage limit, the breaker, the owner's queue); `idle` never says "nothing
  ready to build" while ait has buildable ready issues. While the engine's
  plan usage report says a window is used up, no job starts; a build that
  died on the limit is a `paused` row until the reset. A red gate's
  `reason` reads `gate red at <step>: <first error> (exit n)`, its `gate
  red` event gains `step`, `errors` and `class` (`branch`, `environment`,
  `flake`), and an environment or flake red is a `waiting` row with cause
  `gate-environment` (not charged, gated again later); the second in a row
  is a `needs_you` item of kind `gate`. A refine job that says the merged
  result does not build sends the issue back with cause `broken-merge`.
  `log <job> --digest` answers `kind` and `state`, and a gate job's step.
  `stats` gains `tokens_by_spend` and `cache_read_pct`; a job's tokens now
  include its engine's subagents. New config key
  `pregate`. Features `gate-diagnosis` and `usage-limit-hold`.
- **2026-12-01, api 1**: the link card's `mismatches` gains the kind
  `orphan` (an issue waiting for the owner still claimed by an aiq worker
  session no job runs as); `fix_link` and each tick release it, and the
  action `answer` releases it first. `aiq run` reads its config before
  every tick; a config it cannot read is a `needs_you` item of kind
  `config` (until it reads again) and a `config refused` event; changed
  keys are a `config reloaded` event with `keys`.

- **2026-12-01, api 1**: each item in `GET /api/<p>/waits` gains
  `headline` (one line in plain words) and `facts`
  (`[{"label", "text"}]`: what happened, likely cause, next step, and the
  like); an item for a review that sent work back also gains `findings`
  (`[{"kind", "file", "line", "text", "open"}]`, `open` a `vscode://`
  link to the file at that line, or null), taken from aiq's own record of
  the review so none is cut short. `ask` keeps the full original text. The
  `verify` `failed` event gains `summary`. Feature `readable-waits`.

- **2026-12-01, api 1**: each chart marker in `GET /api/<p>/bridge` (and
  the pages with an Over time chart) gains `kind`: `owner`, `setting`,
  `delegate` or `breaker`; markers come oldest first.

- **2026-12-01, api 1**: `aiq regate <ID>` and the action `regate` (a
  `Blocked on you` item blocked by red gates offers it); feature `regate`.
  The gate gets `AIT_EXE` (the config's `ait`, when it is one program
  file). `aiq update`, `--rollback` and `POST /api/update` answer `BUSY`
  (retryable) while a gate runs in any project.

- **2026-12-01, api 1**: the `Transcript sample` items in
  `GET /api/<p>/waits` are picked once per week and kept: jobs that finish
  later no longer replace them, so at most three appear a week.

- **2026-12-01, api 1**: a job's `boot_tokens` is empty when the job
  resumed an engine session; only fresh build sessions are compared with
  `boot_budget`. The `boot` item's `reason` in `needs_you` is reworded: it
  names the fresh session, roughly how much of it was the brief, and
  `NEXT: run aiq boot-cost`. A `tools.<kind>` that names `--tools` replaces
  the command's own `--tools`.

- **2026-12-01, api 1**: `aiq tick` gives up the claims aiq's sessions
  still hold on dropped, done or released issues, one `released` row each
  in `issues`.

- **2026-12-01, api 1**: `aiq update`, `GET /api/version`,
  `GET /api/update/latest`, `POST /api/update` and
  `POST /api/update/upload`; error code `UNAVAILABLE`; feature `update`.
  `aiq run` restarts itself after an update.

- **2026-12-01, api 1**: `aiq status --json` gains `warnings`; a published
  queue row may carry `missing`. An untracked file identical to the one a
  publish adds no longer holds it.
- **2026-12-01, api 1**: `aiq serve` gains `/api/<p>/measures`, the actions
  `set`, `stop`, `unqueue` and `push`, the job fields `steps`, `dir` and
  `stoppable`, and option kinds `job` and `link` on Waits items. New config
  key `baseline`. Feature `dashboard-controls`.
- **2026-12-01, api 1**: first written contract. `aiq version --json` gains
  `schema`, `api` and `features`. `aiq serve` gains `/api/<p>/bridge_core`
  and `/api/<p>/bridge_ait`.
