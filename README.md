# aiq — a merge queue that never waits for your checkout

`aiq` is a single executable that publishes finished work to `main` in a
repository whose backlog lives in [ait](https://github.com/cryptton2004/issue-tracker).
It is being built in slices. When it is done it will also start headless
`claude` / `codex` workers in their own worktrees, so work moves without a
scheduled prompt or an open session.

**Today (S1–S6a):** publishing to main, integrating reviewed issues in
batches, surviving restarts, checking that the gate still fails, and
building ready issues with headless workers, and reviewing them blind with
another model.

- You keep working on `main` in your own checkout. aiq fast-forwards it and
  lets git's own overlap rule decide: your edits, staged files and untracked
  files on paths a publish does not change never block it, and stay exactly
  as they were.
- When one of your changes *is* on a path the publish changes, the publish is
  held, `aiq status` names the path, and it goes through on the next tick once
  that path is clean. Nothing of yours is stashed, reset or overwritten.
- The queue is stored in git itself (`refs/aiq/queue/`), so a crash loses
  nothing.
- An issue in review whose reviews are done is merged with main, gated, and
  published by `aiq tick` / `aiq run`, with no session open: the merge
  carries its proof (criteria with evidence, reviews) and `Issue-ID`, the
  issue is closed in ait, and its worktree and branch are removed. A red gate
  or a conflict sends it back for rework (blocked on a repeat); evidence that
  does not hold keeps it in review with a note.
- A crash or a reboot loses at most one gate: gate results are kept by tree,
  so a green tree is never gated twice, and whatever was left half-done is
  finished on the next tick. One `aiq run` serves every registered project;
  `aiq status` says when it has stopped.
- Changes to protected paths (your gate scripts, aiq's own config) wait for
  your `aiq allow <ID>`.
- Up to three reviewed issues land in one gate. If that gate is red, the
  oldest is gated alone: green, it lands at once and the rest are batched
  again; red, it alone goes back for rework. An issue is never charged for a
  batch's red.
- Ready issues are built by headless `claude` (or any engine you configure)
  in their own worktrees, up to `workers` at once: aiq claims the issue,
  writes the brief, watches the worker (time limit, no-progress stop) and
  submits the finished work for review itself. A worker that stops is
  resumed once in the same session; a second stop blocks the issue and
  wakes you. No new build starts while too many items wait on you.
- Rework goes back to the worker that built it, in the same model session,
  with the reason. Optional per project: a token budget per job (paused at
  85%, resumed later), a folder of skills copied into each job, and a clean
  room (`aiq clean-room on`) where workers load nothing but their brief and
  pack. `aiq status` tells you when workers start up too expensive, and
  `aiq lint-prompts` / `aiq boot-cost` check your prompts and that cost.
  `tools.<kind>` gives each kind of job only the tools it needs, which is
  where most of the start-up cost is.
- Submitted work is reviewed by another model that sees only the outcome,
  the criteria and the diff, never the builder's notes. If it asks for
  changes, the issue goes back to its builder with the findings. Issues
  labelled `risk-low` skip the review; for `risk-high` ones a second pass
  tries to disprove each finding before it can send the work back.
- Optional holdout checks run after the gate, never shown to workers. A
  reviewed issue whose proof points at the wrong test gets a small job that
  re-points it, without a new review or a new gate.
- Work an agent files is built only once you promote it, and agents may
  file only `ideas_per_day` ideas a day. Rework briefs show how earlier
  issues refused for the same reason were fixed, from what actually landed.
- With `frame_jobs = on`, a planning model answers a worker's question
  before the issue is built again, and splits issues you approved for
  framing into ready child issues (never adding outcomes). Off, a question
  blocks the issue for you.
- A conflict with main is first handed to a small job that resolves only
  the conflicted lines; aiq commits the merge and lands it, with a new review
  if anything else changed. Only a failed resolution is sent back.
- Every 20 publishes (or weekly), a retrospective reads aiq's own records
  and proposes up to five changes as ideas for you to accept or drop.
- A build stopped at its token budget leaves a handoff naming the commits
  it was written at; the next brief flags it stale if main moved since.
- A worker repeating the same tool call, or a rework that changes nothing
  the refusal named, is stopped as making no progress. `aiq workers <n>`
  caps workers across every project on the PC.
- `aiq start|submit|release` let you (or an agent you run) work an issue
  by hand through the same checks; `aiq delegate <ID>` hands any issue to
  aiq at once; `aiq push` puts main on origin.
- If the gate fails on main itself (two different issues red on the same
  test neither touched), nobody is charged: integration waits, aiq files a
  P0 bug that the workers build first, and `aiq status` says main is red.
- `aiq pause` / `aiq resume`, and an optional `peak_hours` window, stop new
  workers while integration keeps going.
- The gate canary: on a schedule aiq runs your gate on a commit you know it
  must fail. If the gate passes it, `aiq status` says so until it fails again.
- `aiq serve` opens a dashboard on http://127.0.0.1:7420/: the Bridge
  (tiles, link to ait, measures, lanes, charts over 24 h, 7 or 30 days with
  markers, DORA, log; all projects together when there are several), Waits
  on me (each decision with its buttons), Work (Delegate on any issue, the
  burst ceiling, job digests), pages for Time, Builders, Ship, Gate,
  Machines, Agents, Cost, Code health and DORA, and Project settings.
  `aiq status` names stalls (reviews done but not integrated, a review
  nobody started, a day with no publish) and why worker slots are idle;
  `aiq status --line` is one line for a SessionStart hook.
- The breaker stops new builds on main red, repeated failed jobs, a plan
  usage limit or too many jobs per publish, and closes when the cause
  clears or on `aiq resume`.
- `aiq log <job>` says what a job did without reading its log, `aiq stats`
  gives the numbers as JSON, `aiq price` puts money on tokens and
  `aiq marker add` marks a change on the charts.
- Trials behind chart markers: an impact list in review briefs, a
  decisions file for planners, and other dispatch orders replayed over the
  recorded picks (`aiq trial`, `aiq replay`).
- aiq can be its own tenant: `tools/aiq/default.cfg` gates it with its own
  quality gate (`tools/aiq/gate.ps1`) and protects its gate, tests, config
  and dependencies.

```
aiq install                 # adds the gate worktree beside the repository
aiq land task/FW-12         # queue a commit and publish it if it can go now
aiq status                  # what is held, and why
aiq tick                    # publish what can go, integrate reviewed issues
aiq run                     # a tick every minute until stopped
aiq project add .           # register this repository for aiq run
aiq serve                   # the dashboard on http://127.0.0.1:7420/
```

Every command also answers in JSON (`--json`) with ait's exit codes. See
[docs/COMMANDS.md](docs/COMMANDS.md) for every command and
[INSTALL.md](INSTALL.md) to build it.

## Coming next

S4b a second project through aiq (when it exists); S9 a dry run on a copy of the game
repository, then the switch.

## License

MIT
