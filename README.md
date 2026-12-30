# aiq — the merge queue and worker crew for a repository run on ait

`aiq` is a single executable that takes a repository whose backlog lives in
[ait](https://github.com/cryptton2004/ait) and moves its work to `main`. It
builds ready issues with headless `claude` (or any engine you configure) in
their own worktrees, has another model review each one blind, gates the
reviewed work, and publishes it to `main`. It never stashes, resets or
overwrites anything in your own checkout. You watch and steer from a local
dashboard; agents and scripts use a CLI that always answers in JSON.
Everything runs on your PC: no server, no account.

What aiq is for, and the test every change to it must pass, is in
[NORTH-STAR.md](NORTH-STAR.md).

![The Bridge: tiles, the link to ait, goal measures and the lanes](docs/screenshots/bridge.png)

## Why not a plain merge queue?

A merge queue lands pull requests that people opened. aiq also does the
work in between, and keeps your own checkout usable while it does.

| | A plain merge queue | aiq |
|---|---|---|
| Who opens the work | People | aiq starts headless workers on ready issues, up to the number of slots you set |
| Your own checkout on `main` | You pull, stash, rebase | aiq fast-forwards it. Your edits never block a publish unless they are on the same paths, and are never touched |
| Review | Someone has to | Another model reviews only the outcome, the criteria and the diff, never the builder's notes |
| A red gate | Often everyone waits, and someone reads the log | The issue of a batch that the failure points at, else the oldest, is gated alone (a batch red only on known-flaky tests is first gated once more as a whole). The reason names the failing step and its first error (or, when no line says error, the step's last line, where a check prints its verdict, never a line that reports a pass), and goes to the builder as rework. A red that was the machine's (a database that did not start, memory running out) or a known flaky test is gated again later and charged to nobody (a known flaky test never is, however often it fails one commit; from the third time Waits on me asks you to fix it). The tracker check failing on other issues holds every gate, with one item on Waits on me naming them, until aiq's own `ait check --git` stops naming them, with no gate in between (when aiq's own check cannot see the problem, the gate is tried again every 15 to 60 minutes); nothing is split. A test that passes on main and that the change does not touch is gated once more before it is charged, and one that then passes its retry on the same commit is recorded as a confirmed flaky test on the Gate page (never a question for you); one that keeps turning gates red gets one urgent bug, which the workers build; a red that repeats on the retry is the change's own. A red whose failing lines name a file the change touched (a test that scans the whole tree and refuses a file the branch added) is the branch's at once: no extra gate, no flaky flag, and never a reason to suspect main. A gate that hangs (no CPU use for 10 minutes) is stopped and gated again, charged to nobody. A gate that runs out of time with nothing named as failing is gated once more, alone, before it is charged. While the PC's memory stays nearly full (85% by default), no new build starts. These numbers, like the size of protected change aiq recommends landing, are cfg keys with aiq's defaults that a project's cfg can change |
| A worker that needs another change first | It asks a person to tell it when that merged | It leaves a `wait:` note naming the issue. aiq parks it, holding no claim, and resumes the same session once that issue has landed on main (git decides, not the tracker). A blocked issue whose reason says `wake: <ID> done` is woken on the first pass after `<ID>` lands |
| Main itself is red | Blame lands on the next PR | aiq files a P0 bug, builds it first, and charges nobody. A push to main from outside aiq is checked before the first branch that turns red on it is charged. A gate that skipped a test proves nothing about it |
| A crash or reboot | The run is lost | Gate results are kept by tree, and expire when the gate itself changes. The queue lives in git. The next tick finishes what was left |
| Is it worth it? | No numbers | Lead time, redo rate, cost per publish, idle slots, DORA, over 24 h, 7 or 30 days, or all time |

## Features

| Area | What you get |
|---|---|
| Publishing | `aiq land` queues a commit and fast-forwards `main` when it can. The queue is stored in git (`refs/aiq/queue/`), and a held publish names the paths in its way |
| Integration | Reviewed issues are merged with main, gated, and published with their proof (criteria, evidence, reviews, `Issue-ID`), up to `batch_max` per gate. The gate runs beside the scheduling loop, so builders keep starting while it runs |
| Workers | Headless builds in their own worktrees: briefs, time limits, a no-progress stop (a worker waiting on a long tool call, such as a pre-gate check, gets longer), token budgets, one resume, rework in the builder's own session. When the engine cannot resume a session or fails before its first turn, aiq carries on in a fresh session on the same branch, never charging the work, and the Bridge counts these as aiq errors. While ait's review lane is full, finished builds wait quietly and no new build starts. `workers` is the one number for how much runs at once: aiq claims an issue only when a worker starts it, and the Bridge warns when ait's WIP limit is lower. Each tick removes worktrees nothing will come back for (a job that died, an issue dropped or sent back to planned) when nothing in them would be lost (line-ending-only changes count as nothing), keeps and names any with work in them in `aiq status`, and gives up a claim whose worker's lease ran out so the issue is offered again. Every job runs at its tier's effort (`effort.<tier>`, medium by default), set by aiq, never taken from your own app. A build starts only when what it needs is done (ait's `needs` links, and a parent's children), and a builder that gives an issue back twice in a row without a question, a wait or a commit sends it to you instead of a third start. A tier that names an engine you have not set is refused when you save it, and one in the config file is one item on Waits on me, not a failed job on every pass |
| Reviews | Blind review by another model, a second pass for `risk-high`, optional holdout checks, evidence jobs, and an optional recheck that runs a red gate's failing tests on the rework before its review |
| Planning | A worker with nothing ready to build frames the next idea or feature you approved for framing in ait (`frame_when_idle`, on by default). Optional frame jobs answer workers' questions. Agents' ideas wait for you. A plan aiq cannot file in ait is never planned again in a loop: it waits for you with ait's reason, and none of it is built. Planners mark each child's build tier, risk and review tier: mechanical work gets a light builder and reviewer, judgement a deep one, and a risky change a second review pass. Children wait for whatever their parent waits for |
| Safety rails | Tooling work (labelled `tooling`, or naming a protected path) is not planned or built until the owner's `aiq approve`, and that approve alone starts any issue, even one the ait approvals file does not cover; planning and retro jobs write needs that belong in aiq as `aiq:` lines the owner reads instead of filing them. Protected paths wait for `aiq allow`, which approves that protected change as it is: a rerun or rebase with the same change needs no new allow, a different change asks again. Waits on me recommends landing only a small change that leaves the gate and aiq's config alone, and otherwise says to read the diff. An allowed change leaves Waits on me at once. A red gate that was not the change's fault is gated again by itself, or with `aiq regate` (no rebuild). When different issues fail the same way and main's own tree, which passed before, fails too when gated afresh, the gate's environment is broken: nobody is charged, every gate waits, Waits on me says so once, and gating resumes by itself once main passes again; tests that never ran are never the change's fault. A criterion only a failing test could prove ("a test reproduces the bug") comes to you before any build, and triage never advises proof the gate would refuse. A tick only decides: each job's own worker checks out its worktree, so a slow disk never holds the factory. A red that fails the same tests again on the same commit (even after a batch) is the change's at once, whatever files it touched. A test that fails most of a project's recent gates (on two issues or more) is the gate's: its reds are not charged and wait, and Waits on me asks you once to fix it. A gate waits for memory headroom on its PC (`gate_memory_start`, and as much free commit as past gates there used) instead of failing at a peak (the gate is told how long it waited, and `aiq stats` and the Gate page show each gate's wait and memory use and each slow test's spread), but only while aiq's own jobs run there and could free it, no new build starts while a gate runs or waits there, and a red from a gate that still hit a peak is the machine's, not charged, once per submission (also a batch red where a test process crashed with a Windows out-of-memory code at that peak). While the engine's plan usage limit holds, no job starts, and a job it stopped resumes after the reset instead of waiting for you. When the engine is signed out or refuses your billing, every job on that PC waits, no issue is charged or blocked, you are asked once, and work goes on by itself after you sign in. While main is red, the next free slot is kept for its fix, ahead of reviews and other builds. The breaker stops new builds on main red, repeated failures, a plan limit or too much wasted work (jobs on tickets refused again for the same cause; jobs aiq or the engine caused do not count), and says what would close it. Rework starts a fresh session with a tight brief when resuming would drag a large one along. Every build, the first one too, stops at three times the project's median first build's tokens (counted over the whole job) and carries on once in a fresh session that is still told what the work was sent back for; a build stopped at its time limit gets one 30-minute continuation only if it committed, else it comes to you with what it was doing; `aiq stats` shows how many landed issues were right the first time and landed without you, what is known of the money (never a missing cost as zero), first-build vs rework tokens, and why builds failed (one cause each) and refusals by cause and issue prefix. Pause and peak hours too. A gate canary checks the gate still fails what it must. Workers start lean (no MCP servers, a short tool list, no subagents unless `subagents = on`, and only their own role's skills, named in their brief: `skills.<kind>`), and a build whose exit cut a subagent short is resumed, not submitted. The start-up cost alarm warns but never stops new builds. A review that ends the same way as an earlier one on the same submission (no verdict, or no fewer files left unread), with no new file left to supply, comes to you at once instead of running again, also after you release it unchanged. A builder aiq stopped twice can get one more fresh try with your standing advice (`stop_advice`) before it asks you; a review column full only of merges waiting to publish or issues waiting on you does not stop new builds; ready work that does not start for 30 minutes shows on Waits on me with the reason |
| Dashboard | `aiq serve`: the Bridge, Waits on me (each decision with its buttons), Work (delegate any issue: it joins your queue and starts at the next free worker, nothing claimed before; each queued issue says why it waits, in the scheduler's own words), the slots a project can really use and the limit holding them (its workers, a machine-wide cap over every project, fair share), and pages for builders (with where the time went), shipping, gate (one run step by step with the chain of steps that finished last, which step got slower and since which gate, and gate time per day, per ship, per issue and per test), machines, agents, cost and DORA. The Bridge shows what the last 24 h cost (the engine's own figure for each run when you set no prices; a resumed session is not counted twice; jobs run on Codex with `--json` are counted too, priced by your price for the model Codex's own session file says it ran) and, for each plan window, when it resets (day and time) and how many hours are left |
| Trials | Split trials run in the same weeks, so their effect is not mixed up with other changes: the impact list on half the reviews, prompts without their prohibition lines, and the delegation pilot (`lead_trial`), in which half of the deep (or labelled) builds may hand bounded work to subagents. An issue keeps its arm for every later build; a build resuming after a cut-off subagent finishes the work itself. `aiq trial lead` reports spend per landed issue per arm, counting the issues that never landed |
| Several projects | One `aiq run` serves every registered project. Free slots go to the project with the least recent worker time for its weight. `aiq project pause`, `resume` and `remove` stop one project, serve it again or take it out, and the running `aiq run` follows at its next tick; a project registered while it runs is served within a minute, with no restart |
| Several PCs | `aiq agent` on a second PC checks it (git, claude, ait, clones, tools), then takes builds, reviews and gates from the host over HTTPS. The host keeps the only aiq.db. "Migrate host to this agent" hands the host role over |
| Machine contract | `--json` everywhere, stable error and exit codes, a versioned HTTP API ([API.md](docs/API.md)) |

| Waits on me | Work |
|---|---|
| ![Waits on me](docs/screenshots/waits.png) | ![Work](docs/screenshots/work.png) |

## Quick start

aiq is one program per PC, not a copy per project. Download the latest
`aiq-…-windows-x64.zip` from the [Releases page](../../releases/latest)
(or build it, see below), put `aiq.exe` in one folder on your PATH, and
register each repository that already uses ait, with its ait:

```
aiq project add D:\code\demo --ait D:\code\demo\tools\ait\ait.exe
aiq install --project demo  # adds the gate worktree beside the repository
aiq run                     # every registered project, a tick a minute until stopped
aiq serve                   # the dashboard on http://127.0.0.1:7420/
aiq serve --lan             # ...and on https://<this PC>:7421/ for your other devices
aiq agent --host <host>:7421 --token <t> --fingerprint <f>   # on a second PC: take some of the work
aiq status --project demo   # what is held, and why
aiq land task/OPS-12         # (from inside a repository) queue a commit and publish it
```

[INSTALL.md](INSTALL.md) walks through it step by step: the config, the
gate, workers, and a smoke test.

## How it works

1. **Ready issues are built.** For each free slot, aiq claims the next
   ready issue in ait, writes its brief, and starts the engine in the
   issue's own worktree. It watches the worker, and submits the finished
   work for review itself once every criterion has its evidence.
2. **Another model reviews it blind.** The review sees the outcome, the
   criteria and the diff, plus the project's own rules file and facts
   command when the config names them (`review_rules`, `review_facts`).
   It may search the codebase for reuse but runs nothing. A diff too
   large for the brief is shown whole file by whole file, and every file
   left out is listed with commands that show them a folder at a time:
   aiq throws away a pass from a reviewer whose commands' output did not
   show each of them and reviews again. A fail that names a file and line
   goes back to the builder at once. Files you mark as generated
   (`review_skip`, or `linguist-generated` in `.gitattributes`) are left
   out of the review, and deleted files are listed by name only, never
   required. A brief too big for the engine's context (`context_tokens`)
   is never sent: the job stops at once and says why. Findings send the issue back to its builder, with
   the reasons, in the same model session. A re-review is told what
   earlier rounds found, what the rework changed and what you ruled on
   the issue, and says of each earlier finding whether it still holds;
   only a finding that still holds makes it a repeat that waits for you,
   while new findings go back to the builder; the second failed review
   (`review_rounds`, default 2) waits for you instead of another build,
   except that findings only about comments or docs get one more
   automatic round first.
   What a reviewer notices beyond that never blocks the merge, and it
   says which kind it is. Wrong behaviour goes to Waits on me: file it as
   an issue, later, or drop it. A promise of the parent issue that does
   not hold yet keeps the parent open: aiq files one issue to check it
   before the parent could close. Tidying is stored and never asked.
   These points never count as open items or pause builds.
   A worker lost to a crash, a reboot or an aiq update is restarted
   without charging the work, and parked as an aiq fault after
   `fault_retries`. What it left running is stopped, or waited for, before
   anything else starts in its checkout. An error on one finished job never stops the tick:
   it is logged, the rest of the work goes on, and a second one parks
   that issue as an aiq fault. Each scheduling pass asks ait for one list and answers the rest from it, a project with no ait of its own uses the ait aiq ships (fetched and kept current with aiq, after a backup of its tracker), one on an older ait is told so, a project with no workers is swept and scheduled every 30 minutes, not every tick, and a project whose ait timed out is not asked again for 10 minutes (doubling up to 2 hours) and shows on Waits on me. Titles, evidence and criteria are fitted
   to ait's length limits before aiq writes them. With `triage_jobs = on` (off by default), a stop
   that would wait on you (a build stopped twice for the same cause or 4 times in all, a review stopped twice, a finish
   refused twice for a cause other than review, an aiq fault, a question while planning jobs are off)
   first goes to a triage worker on another model (`tier.triage`, else `tier.deep` or `tier.standard`, whichever did not do the work). It may only propose
   one action aiq allows for that stop: start again, review or gate
   again, a ruling taken from a line of your `decisions` file, a split
   for you to decide, or "this is yours". aiq applies it once, as its
   own answer; Waits on me lists it under "Decided for you", where you
   can overrule it.
3. **Reviewed work is gated and published.** aiq merges it with main,
   runs your gate (once per tree), and publishes it to `main` with its
   proof. A red gate or a conflict sends it back to its builder with the
   failing step and its first error. Evidence that does not
   hold keeps it in review with a note, and status says why it waits.
   A cited test may name a test by its method alone (`test:M` for the
   gate's `Class.M`) or a whole class (`test:Class`); a name two classes
   share is refused as ambiguous. When only a key's spelling is off
   (`-` for `.`, spaces for dashes) and one passed test reads the same,
   aiq re-points the key itself. A green gate with only misnamed keys
   never wakes you: an evidence job or the builder picks from the gate's
   candidates, and a repair never swaps a test for weaker proof. Set
   `test_keys` and none of this guessing happens: aiq lists your tests at
   submit and sends back any cited name that is not on the list (or the
   whole class of one) before a review or gate is spent on it. If that
   command (or your `pregate`) keeps failing, aiq pauses it and tells you
   instead of blaming the work. Even
   without it, a cited test that no gate ever passed and whose name your
   code never writes goes back at submit. Work no test can prove (a document, a setting, a check
   that already holds) is proven by `file:<path>`, a file the change
   writes, or `review:`, which the blind reviewer checks (`review: handoff` shows
   it the builder's last handoff as a claim to check); such an issue
   always gets its review. A rule a script can check ("no label is left in
   these folders") is better cited as `check:<name>`, a check you name in
   the config: aiq runs it when the builder stops and sends a red one
   straight back, instead of a reviewer reading the tree round after
   round.
4. **You decide what only you can.** Questions, protected paths, agents'
   ideas and the same failure twice wait for you on Waits on me. Nothing
   else does.

## Recommended practices

aiq can only be as quick and as fair as the gate and tests you give it.
These habits save the most red gates, repeated reviews and waiting:

- **Put every test that reads the whole tree into `pregate`:** pinned
  counts, snapshots, allowlists, registration lists, architecture rules.
  Any change can break them, and its builder cannot guess it. Give them one
  test category, so a new one joins by itself. Without this, each miss costs
  a review and a full gate.
- **Set `recheck`, and let it run any test the gate can report,** also the
  rows of a parameterised test. aiq uses it to tell a flaky test from a real
  failure, to find which issue of a batch broke, and to send that issue back
  without another gate. It must judge a test as the gate does, and should leave a test
  it cannot run out of both result files, never report it as passed.
- **Set `test_keys` from the same list of tests and filters the gate uses.**
  A name the gate never runs must not be on it. If one test has a name the
  script cannot read, skip it and say so on stderr. While the script
  fails altogether, aiq checks against an older list: the last one it
  printed, or what the newest green gate passed.
- **Do not rebuild what aiq does.** Rerunning failed tests, flaky-test
  tracking, waiting for memory and stopping a hung gate are built in. Your
  scripts only need what is special to your project.
- **Watch the gate's time.** Write `test-times.txt`, and split parallel
  tests by those times, not by a list kept by hand. Move very long tests to
  a nightly run. Keep `gate_timeout_minutes` at about twice a normal green
  gate, and raise it as the suite grows.
- **Leave room under size limits.** A file whose limit is its present size
  fails on the next line anyone adds. Split it, or give it headroom.
- **Tell builders to commit as they go, and to run tests in one call that
  waits.** A stopped builder then loses little. One that keeps asking
  whether the tests are done reads its whole conversation again each time.
- **When you build by hand, start from main and submit once, when it is
  finished.** Each submit needs a review of its own; a pass
  for the one before does not count. A branch may start from another
  unfinished one, once that one is submitted: it is reviewed on its own part
  and lands after it.

[INSTALL.md](INSTALL.md#12-more-recommended-practices) has more, on the
gate, on issues and their proof, and on workers.

## Your data and safety

- Your checkout is never stashed, reset or overwritten. A publish that
  would touch a path you changed waits until that path is clean.
- aiq keeps its own records (jobs, events, the gate cache) in `aiq.db`
  under `AIQ_HOME`, never in the repository. The backlog stays in ait.
- The publish queue is git refs, so a crash loses nothing. A crash loses at
  most one gate run.
- Gates can run only the tests a change can reach (`gate_scope = affected`,
  off by default). Main then gets its full run after at most 10 landings or
  3 hours, before anything else is gated or published. If one landed change
  clearly broke that run, aiq takes it back off main and returns it to its
  builder.
- Something urgent? **Gate next** (a button on the Gate page, or
  `aiq gate-next <ID>`) gates one reviewed issue before the others, with
  every check it would have had anyway. For a real hotfix, **Land now**
  (`aiq land-now <ID>`) puts it on main with only the quick check; main's
  full run follows at once, and a hotfix that broke main comes back off it.
- Once a gate goes green, what happens next to each issue is written down:
  waiting, queued (and why), an error, or published (by the gate, a tick or
  your own `aiq land`). A publish that keeps failing is parked on Waits on
  me after `publish_retries` tries instead of looping or going silent, and
  `aiq unpark` lets it go again. `aiq run`'s console lines are also kept in
  `AIQ_HOME/logs/run.log`, so they survive a run with no console.
- Console colours have a meaning: red failed, yellow waits for you, green is
  published, and everything else is plain. Colours left behind by programs
  aiq starts no longer reach aiq's lines. `NO_COLOR=1` turns colours off.
- The dashboard listens on `127.0.0.1` only, and accepts actions only from
  its own page. `aiq serve --lan` also opens it to your other devices over
  HTTPS, each with its own token (`aiq remote add <name>`); updating aiq
  stays on this PC. Settings, Stop, the publish queue and pushing are all
  there. Every config key is on Project settings, with its default, and
  can be changed for a while (say, a larger review limit for a wide
  refactor for one day) and goes back by itself; commands and paths
  change only on this PC's own dashboard, never over the LAN.
- Telemetry stays on your PC.
- Issue text, commit messages and worker output are treated as data, never
  as instructions.

## Updating

In the dashboard, open Project settings: the **aiq version** panel checks
for a newer release and installs it, installs an `aiq.exe` or release zip
from your PC, or rolls back to the one before. From a terminal,
`aiq update` does the same (`--check`, `--from <file>`, `--rollback`).
An update waits for a running gate: while one runs it changes nothing and
says so.

The new aiq is tested before it replaces the old one, and the release zip
is checked against its published sha256. Workers already running finish on
the old exe, `aiq run` restarts on the new one after its current tick, and
the dashboard restarts itself. Both notice a replaced exe file however it
was replaced. A PC has one aiq: a second copy (for example one inside a
project) is refused for `run`, `serve` and `update` and told which file to
use, so the dashboard and the run never sit on different versions. The
Bridge's Machines tile shows the run's version, and says so when an update
waits for the run to restart. aiq.db upgrades itself on first use; an old
run or dashboard that then meets the upgraded aiq.db restarts onto the
installed aiq by itself. A rollback to an aiq that does not know the
upgraded aiq.db is refused.

Config changes need no restart: `aiq run` reads the config again before
each tick. After a crash, a reboot or a stopped `aiq run`, the first tick
gives up the claims left by workers that are gone, so you can answer the
issues they blocked.
When the engine hits a usage or rate limit, the build waits for the limit
to reset and carries on in the same session; it is not counted as a failed
build and never lands on you.

Release notes are on the [Releases page](../../releases); the API changelog
is at the end of [API.md](docs/API.md).

## Limitations

- One PC is the host: it keeps aiq.db, the queue and main. Other PCs can
  run its jobs and gates as agents (`aiq agent`), and take the host role
  over (`aiq migrate`), but there is one host at a time.
- Workers run as you, with your own `claude` login. There are no separate
  accounts. aiq refuses a worker the owner's commands (`allow`, `land` and
  the rest), which stops mistakes, but not a program that means harm.
- Built for Windows. CI also builds and tests it on Linux.
- It needs ait: aiq never keeps its own backlog.

## Documentation

| You want to | Read |
|---|---|
| Install it in a repository | [INSTALL.md](INSTALL.md) |
| Every command, config key and the dashboard | [docs/COMMANDS.md](docs/COMMANDS.md) |
| Drive it from a program (JSON and HTTP contract) | [docs/API.md](docs/API.md) |
| Work on the code | [AGENTS.md](AGENTS.md), and "For developers" in [COMMANDS.md](docs/COMMANDS.md#for-developers-agents) |

## Building from source and contributing

```
.\build.ps1            # release build, copies aiq.exe to the repository root
.\build.ps1 -Gate      # run the quality gate first
```

or `cargo build --release`. The result is `target/release/aiq.exe`.
To use a build, install it over your one aiq with
`aiq update --from target\release\aiq.exe` rather than keeping a second copy.
Dependencies (`rusqlite` with bundled SQLite, `serde_json`) are pinned by
`Cargo.lock`. Every change must pass the quality gate, which CI also runs:

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The scenarios drive a real ait through `AIT_EXE`. `build.ps1 -Gate` finds
the sibling `..\issue-tracker` build by itself. CI downloads the ait
release pinned in `tools/aiq/ait-version` and checks its sha256. The code is written and maintained by
AI agents under the rules in [AGENTS.md](AGENTS.md): no `unsafe`, no panics
in normal code, tests for every behaviour, and no new dependencies without
approval. Each change goes through its own pull request with green CI.

With Docker, `tools/bench/compose.yml` replays CI's Linux job in a box
sized like its runner (4 CPUs, 16 GB): format, clippy and the tests with
the scenario time budget enforced, then the slowest scenarios. Put the
pinned ait's Linux build at `tmp/ait-linux/ait` first. Then run
`docker compose -f tools/bench/compose.yml run --rm ci`. A dry run of the
Release workflow
(`docker compose -f tools/bench/compose.yml run --rm release`, `BUMP=minor`
for another bump) bumps the version on a copy of the last commit, builds
with `--locked` and packages the zip, and pushes or publishes nothing. It
builds the Linux binary, so it proves the steps, not the Windows file users
download. Results land in `tmp/bench/`.

To publish a release, open the Actions tab, pick **Release**, click
**Run workflow** on `main` and choose the bump: `patch` (the default,
0.1.0 → 0.1.1), `minor` (→ 0.2.0), `major` (→ 1.0.0) or `none` (release the
version already in `Cargo.toml`). The workflow writes the new version into
`Cargo.toml` and `Cargo.lock`, builds, pushes a `Release vX.Y.Z` commit to
`main` and publishes the release with the zip on that commit. Pushing a
matching tag yourself (`git tag v0.1.0 && git push origin v0.1.0`) releases
the version in `Cargo.toml` without bumping it. Either way the workflow does
not run the tests again: it releases a commit only if CI passed on it
(waiting up to 25 minutes for a CI run still going), and nothing is pushed
if that check or the build fails.

## License

[MIT](LICENSE)
