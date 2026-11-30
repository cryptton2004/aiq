# aiq commands

What is built today (slices S1 to S5 of the design, and S6's blind review). Every command takes `--json`,
`--repo <path>` (default: the current folder) or `--project <name>` (a
registered project), and `--config <file>`.

## Exit codes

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

## Config

`key = value` lines, `#` comments. Read from `--config`, else `AIQ_CONFIG`,
else `tools/aiq/default.cfg` in the repository's main worktree. A missing
default file means every default. Unknown keys are refused (exit 2).

| Key | Default | Used from |
|---|---|---|
| `main_branch` | `main` | S1 |
| `worktrees` | `../{repo}.worktrees` (relative to the main worktree; `{repo}` is its folder name) | S1 |
| `ait` | `AIT_EXE`, else `ait` on PATH | S2 |
| `gate` | none: integration refuses until it is set | S2 |
| `gate_timeout_minutes` | `45` | S2 |
| `evidence_check` | none (skipped) | S2 |
| `task_branch` | `task/{id}` | S2 |
| `refuse_blocked_same` / `refuse_blocked_total` | `2` / `3` | S2 |
| `session_prefix` | `aiq-` (aiq writes to ait as `aiq-integrator`) | S2 |
| `tick_seconds` | `60` | S2 |
| `protected_paths` | `tools/aiq/*.cfg` and the gate script's path (when relative); comma-separated globs (`*`, `**`, `?`; `dir/` = everything under it) | S3 |
| `stale_tick_minutes` | `5` | S3 |
| `batch_max` | `3` (most issues in one gate) | S4 |
| `canary_commit` | none (no canary); a commit or ref the gate must fail | S4 |
| `canary_hours` | `24` (how often the canary runs) | S4 |
| `engine.<name>` | none: build dispatch is off until one is set | S5 |
| `resume.<name>` | none (a resume starts the engine afresh, same ait session) | S5 |
| `tier.light` / `tier.standard` / `tier.deep` | `claude:haiku` / `claude:sonnet` / `claude:opus` (`engine:model`) | S5 |
| `workers` | `2` (builds at once in this project) | S5 |
| `lanes` | none (one lane); `A,B \| C` gives one build at a time per group of prefixes | S5 |
| `timeout.build` | `150` minutes | S5 |
| `stall_minutes` | `20` (no new engine output that long stops it) | S5 |
| `needs_you_max` | `5` (owner items at which no new build starts) | S5 |
| `goal` | none; one line put at the top of every brief | S5 |
| `prompt.build` | none; a file (in the repository) appended to every build brief | S5 |
| `prompt_prohibitions_max` | `3` (`aiq lint-prompts` fails a prompt with more prohibition lines) | S5 |
| `tools.<kind>` | none; engine words appended to the command of every job of that kind (`build`, `verify` (reviews and refutations), `evidence`, `frame`, `refine`, `retro`), first run and resume alike, to give it fewer tools, e.g. `tools.verify = --tools Read,Write,Bash,Grep,Glob` (a job still needs the tools its brief asks for, such as writing its verdict file) | S8 |
| `pack.build` / `pack.build.<PREFIX>` | none; a folder (in the repository) copied into each build job, its path put where a command says `{pack}` | S5 |
| `clean.<name>` / `clean-resume.<name>` | none; the commands used instead of `engine.` / `resume.` while the clean room is on | S5 |
| `budget.build` | `0` (none); tokens per build job, stopped and paused at 85% | S5 |
| `budget_pause_minutes` | `60` (how long a job paused at its budget waits) | S5 |
| `boot_budget` | `0` (none); start-up tokens over it raise a Needs-you item | S5 |
| `verify.<name>` | none (`engine.<name>` reviews) | S6 |
| `timeout.verify` / `budget.verify` | `60` minutes / `0` (none) | S6 |
| `review_diff_lines` | `800` (diff lines put in a review brief) | S6 |
| `prompt.verify` / `pack.verify[.<PREFIX>]` | none; as `prompt.build` / `pack.build`, for reviews | S6 |
| `holdout` | none; a command run after a green gate on the same tree (same contract as `gate`); red refuses like a red gate | S6 |
| `timeout.evidence` / `budget.evidence` / `prompt.evidence` / `pack.evidence` | `20` / `0` / none / none (evidence jobs) | S6 |
| `auto_promote` | `off`: an issue an agent filed and an agent made ready is not built | S6 |
| `ideas_per_day` | `10` (ideas agent sessions may file per project in 24 h; extra ones are dropped) | S6 |
| `frame_jobs` | `off`; `on` lets planning jobs answer workers' questions and split approved issues into children | S6 |
| `tier.frame` / `timeout.frame` / `budget.frame` / `prompt.frame` / `pack.frame` | `claude:sonnet` / `30` / `0` / none / none (frame jobs) | S6 |
| `timeout.refine` / `budget.refine` / `prompt.refine` / `pack.refine` | `20` / `0` / none / none (refine jobs, light tier) | S6 |
| `retro_every` | `20` publishes (also weekly); `0` turns the retrospective off | S6 |
| `timeout.retro` / `budget.retro` / `prompt.retro` / `pack.retro` | `30` / `0` / none / none (retro jobs, standard tier) | S6 |
| `prohibition_trial` | `off`; `on` splits issues into two arms, with and without the prompt's marked prohibition block (`aiq prohibitions`) | S5 |
| `burst_max` | `10` (jobs on the machine above which `aiq delegate` waits) | S7 |
| `bug_prefix` | `BUG` (the prefix of the bug aiq files when main is red) | S6 |
| `peak_hours` | none; local windows `HH:MM-HH:MM [Mon-Fri]`, `;`-separated, in which no worker starts | S6 |
| `resume_hours` | `24` (rework resumes the builder's engine session if its last build ended this recently) | S5 |
| `breaker_failures` / `breaker_window` | `3` / `30` minutes (failed jobs in the window that open the breaker; `0` turns this cause off) | S8 |
| `ceremony_max` / `ceremony_min_jobs` | `6` / `12` (more jobs per publish than this over 24 h, once that many jobs ran, opens the breaker; `0` turns it off) | S8 |
| `gate_wait_minutes` | `120` (reviews done this long and still not integrated is a `STALLED: gate wait` line) | S8 |
| `gate_resources` | none; comma-separated names of what the gate holds (e.g. `gpu,db`), shown on the Gate page | S8 |

A command is one line: a program and its arguments, double quotes around an
argument with spaces; no shell runs it.

The other keys of the design (`log_days`,
...) are accepted now and used by later slices.
`default.cfg` in this repository lists them.

## `AIQ_HOME`

Shared by every project on the machine: `AIQ_HOME` if set, else
`%LOCALAPPDATA%\aiq` (Windows), else `$XDG_DATA_HOME/aiq` or
`~/.local/share/aiq`. It holds `projects.cfg` (the registry), `aiq.db` (the
event log, jobs, the gate cache, kv; SQLite in WAL mode, numbered
migrations), `run.lock` and `heartbeat`.

## `aiq project add <path> [--name <n>] [--weight <w>]`, `aiq project list`

Registers a repository (its config must load) under a name (default: its
folder name). The same folder under two names is refused (4). `--project
<name>` then reaches it from anywhere.

## `aiq workers [<n>|off]`

The machine-wide cap on worker processes (build, review, evidence, frame,
refine and retro jobs), over every project on this PC; kept in aiq.db.
Each project's own `workers` still applies, lowered by the cap less the
jobs running in other projects. When the cap binds, the idle row says
`the machine's <n> workers are busy`. `off` removes it.

## `aiq install`

Checks the config and adds the gate worktree, `<worktrees>/gate`, detached at
main. The owner's checkout stays on main and is not touched. Running it again
changes nothing. Refuses (4) when that folder exists and is not a worktree.

It also prints the one PowerShell line that registers `aiq run` in Task
Scheduler (at log on, never a second instance, restarted on failure, no time
limit).

JSON: `{"gate_worktree", "created", "config", "config_keys", "main", "project",
"scheduled_task"}`.

## `aiq clean-room [on|off]`

Shows, or sets, the clean room for this project (see Workers).

## `aiq lint-prompts`

For every `prompt.*` file: its lines, words, and the lines that are
prohibitions ("never", "don't", "do not", "must not"). The referee's rules
are enforced in code, so a prompt with more than `prompt_prohibitions_max`
of them fails (exit 7).

## `aiq boot-cost`

Runs every `engine.*` and `clean.*` command once in the repository with a
one-line brief, and reports the input tokens of its first request: what
every worker pays before it reads its task. Each `tools.<kind>` is measured
on each of those commands too (`engine.claude + tools.build`), so the
saving from trimming a kind's tools shows next to the plain command. Run it on the PC where the
workers run; it calls the model. Logs go under the repository's
`.git/aiq/boot-cost/`. A command that exits non-zero (not signed in, a
wrong path) measures nothing: aiq refuses with exit 7 (`CHECK_FAILED`),
naming the command and its log. An engine's own placeholder messages
(`<synthetic>`) are never counted as a request.

## `aiq start|submit|release <ID> --as <session>` (S7)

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
- `release [--note t]` gives the issue back (the note first).

## `aiq delegate <ID>... [--now]` (S7)

Hands issues to aiq in any state (design §15): idea or planned becomes a
frame job (your order is the approval, whatever `frame_jobs` says); ready
becomes a build (a refused one resumes its builder's session); in review
waits for its review on the next tick; blocked or a decision, or ready
with an open question or without criteria, is not started: the row says
`waits on you` with the one question. An issue another session holds is
`busy`. Delegations are not limited by lanes or `workers`, only by
`burst_max` jobs running on the machine; peak hours and `aiq pause` refuse
(5) unless `--now`. Each one is an event (`delegate`, by the owner).

## `aiq push [--remote r]` (S7)

The owner's push of main (default remote `origin`): `ait backup`, `ait
check --git` (problems refuse with 7), then a fast-forward-only push of
main; git refuses anything else (4) and aiq never forces. Refused (4)
inside a worker (`AIQ_JOB_TOKEN` set).

## `aiq serve [--port n]` (S8)

The dashboard, on `http://127.0.0.1:<port>/` only (default 7420; `--port 0`
picks a free one). The first line it prints is `{"url": ...}`; it runs until
stopped. One built-in page over a small JSON API. With more than one
project, an **All projects** pill shows every project's Bridge together.

- **Bridge**: tiles (Needs you, Builders, Breaker, Ship train with its ETA
  from the median gate time, Main, Gate, Machines, Ceremony), the link to
  ait (its version, call time, last good call, and mismatches), the plan
  usage limit when the engine last reported one, goal measures now and over
  the window before ("was"), lanes (running jobs, then queued ready issues,
  dimmed), charts over 24 h, 7 days or 30 days (builders, waiting for you,
  shipped, breaker open, paused) with the owner's markers and automatic
  ones (setting changes, delegations, breaker), the last 24 h, DORA and the
  event log. A marker is added from the chart (name, optional minutes).
- **Waits on me**: blocked issues that wake the owner, holds on a protected
  path, held publishes, open questions on ready issues, agent ideas not yet
  promoted (unless `auto_promote = on`), missed scheduled jobs (a
  retrospective more than 8 days overdue, a job paused at its budget whose
  resume time passed 2 h ago), the canary and start-up alarms, and three
  job transcripts a week to read (marked read from the page), each with
  what is asked, what changes, why it is the owner's, its buttons and the
  command that does the same.
- **Work**: every open issue with what delegating it would do, a Delegate
  button, the burst ceiling (`burst_max`) and recent jobs with the digest
  kept at each job's end (see `aiq log`) and its start-up tokens.
- **Pages**: Time (where the time went, idle slot hours), Builders (slots,
  builds, why slots are idle), Ship (publish queue, published, refused),
  Gate and Code health (gate runs, median, flaky tests: failed, then green
  on the same tree), Machines (CPU, memory, free disk, worktree size,
  worker processes and tick time from the samples `aiq run` takes each
  minute), Agents (per engine, model and job kind: runs, exit 0, tokens,
  money; review reject rate and findings per lens; shown only, aiq does not
  re-route by it), Cost (tokens per day, costliest jobs, prices) and DORA
  (7 and 30 days, graded Elite to Low).
- **Project settings**: clean room, pause/resume, automatic promotion and
  the burst ceiling as switches; the referee (gate, protected paths,
  canary) and goal line read-only; every change so far.

`GET /api/projects`, `GET /api/<project>/{bridge,waits,work,settings}`,
`GET /api/*/bridge` (every project), `GET /api/<project>/page/<name>`
(`time`, `builders`, `ship`, `gate`, `health`, `machines`, `agents`,
`cost`, `dora`), each taking `?range=24h|7d|30d`,
`GET /api/<project>/job/<n>`, `POST /api/<project>/action` with `{"do": ...}`:
`delegate` (`ids`, `now`), `burst` (`value`), `clean_room`, `auto_promote`
(`on`), `pause` (`reason`), `resume`, `answer` (`id`, `text`: an `answer:`
note as the session `owner`, and ready again if blocked), `refuse` (`id`,
`text`: back to ready with the reason), `allow` (`id`), `promote` (`id`:
planned, or ready if planned with criteria), `drop` (`id`), `fix_link`
(releases aiq claims no job holds, sends in-review issues whose branch is
gone back to ready, and lists what is left), `marker` (`text`, `minutes`),
`read` (`id`: a sampled transcript read). Each action takes its
command's own path and is an event. A POST must carry `X-Aiq: 1` and, if
it has one, a same-origin `Origin`, so another site cannot act (403).
`burst_max` and `auto_promote` set here (aiq.db) win over the config file.

## The breaker (S8)

While the breaker is open no new build starts in the project; reviews,
evidence, integration, publishes and the main-red fix go on. It opens on
main red, on `breaker_failures` failed jobs within `breaker_window`
minutes, on a plan usage or rate limit the engine reported, or on too much
ceremony (more than `ceremony_max` jobs per publish over 24 h, naming the
three issues with the most jobs). It closes by itself when the cause
clears, or on `aiq resume`, which starts every window afresh. Each opening
and closing is an event and a marker on the charts; the idle row says
`breaker open: ...`.

## `aiq log <job> [--digest | --tail n | --grep text]`

What a job did without reading its log. The digest (default) is kept at
the job's end: tool calls by name, denied calls, files changed, commits,
criteria checked, errors (repeats counted), the engine's result and the
last text. `--tail n` gives the last lines (at most 200), `--grep text` the
matching lines (at most 50).

## `aiq stats [--since 7d]`, `aiq price [<model> <in> <out> [<cache read> [<cache write>]]]`

`aiq stats` prints the dashboard's numbers as JSON for every project (or
the one `--repo`/`--project`/`--config` names): publishes, refusals and
their causes, jobs, tokens and money (per publish too), redo and escape
rates, review reject rate, findings per lens, lead time, time to restore
and DORA with grades. `--since` takes `30m`, `24h` or `7d`.

`aiq price` sets what a model costs per million tokens (cache read
defaults to a tenth of input, cache write to 1.25 times input) and lists
the prices. A price applies to every model whose name contains it. Without
prices, money shows `-`.

## `aiq marker add <name> [--minutes n]`, `aiq marker list`

A marker on the dashboard's charts (a new prompt, a model change), with an
optional span. `aiq run` also samples the machine (CPU, memory, free disk,
worker processes, tick time) and each project (builds, waiting, ready,
paused, breaker) once a minute for the charts and the Machines page.

## `aiq pause [--reason r]`, `aiq resume`

Stops (or restarts) new workers, builds and reviews, in this project.
Running jobs finish; integration goes on. `aiq status` shows `paused`.
`aiq resume` also closes the breaker.
The `peak_hours` window does the same on a schedule (local time; a worker
whose time limit would run into the window does not start either). The idle
row says why (`paused: ...`, `peak hours (...)`).

## The gate canary (S4)

With `canary_commit` set to a commit the gate must fail (for example a tag
on a commit with a deliberately broken test), each tick checks whether
`canary_hours` have passed since the last canary. If so, it runs the gate on
that commit in the gate worktree (`AIQ_CANARY=1`, no cited tests). Red is
`ok`. Green is an `alarm`: the gate may be catching nothing, and
`aiq status` shows it under `needs_you` until a later canary run is red
again. No model is called; main is never touched.

## Restarts (S3)

A restart loses at most one gate:

- Each gate result is cached in aiq.db by tree. A tree gated green (with every
  cited test passed) is never gated again: killed after a green gate, the
  next tick publishes without one. A red result is charged to the issue once
  (`charged`), even if aiq died before writing the refusal.
- A gate job a dead aiq left `running` becomes `interrupted`; its gate
  process is stopped only when it is proven to be that job's (Linux: the
  job's token in its environment; Windows: the gate's program image).
- Killed after the publish, the next tick finds the `Issue-ID` merge on main
  and only closes the issue and cleans up.

## The publish rule

- With main checked out in the owner's checkout, a publish is
  `git merge --ff-only` there, after checking that the checkout is still at
  the main aiq read. Staged, unstaged and untracked changes on paths the
  publish does not change are kept as they are.
- It is held when a local change sits on a path the publish changes (the same
  rule git applies), when a file on disk sits where the publish adds a tracked
  file or folder (git would overwrite an ignored file silently), or while a
  merge, rebase, cherry-pick, revert or bisect is paused in that checkout.
- With no checkout on main, only the branch moves, by a compare-and-swap
  `git update-ref`.
- The queue lives in git as refs under `refs/aiq/queue/`. An entry is removed
  only after main has the commit, so a crash at any point loses nothing.
- One publish at a time per repository: an OS lock on
  `<git-common-dir>/aiq/publish.lock`, released when the process ends.

## `aiq version`, `aiq help`
