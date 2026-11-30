# aiq commands

What is built today (slices S1 and S2 of the design). Every command takes `--json`,
`--repo <path>` (default: the current folder) and `--config <file>`.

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

A command is one line: a program and its arguments, double quotes around an
argument with spaces; no shell runs it.

The other keys of the design (`batch_max`, `workers`, `peak_hours`,
`engine.*`, `tier.*`, ...) are accepted now and used by later slices.
`default.cfg` in this repository lists them.

## `aiq install`

Checks the config and adds the gate worktree, `<worktrees>/gate`, detached at
main. The owner's checkout stays on main and is not touched. Running it again
changes nothing. Refuses (4) when that folder exists and is not a worktree.

JSON: `{"gate_worktree", "created", "config", "config_keys", "main"}`.

## `aiq status`

Reads only. Held publishes come first, with the paths in the way; then main,
the owner's checkout (the worktree that has main checked out), the gate
worktree and the queue.

JSON: `{"main": {"sha","subject"}, "checkout", "gate_worktree": {"path","present"},
"queue": [{"sha","subject","state", ...}]}`. Queue states:

- `ready`: publishing now would fast-forward main.
- `held`: `paths` lists local changes in the owner's checkout on paths this
  publish changes, or `reason` names an operation in progress there (a merge,
  rebase, cherry-pick, revert or bisect).
- `behind`: waits for the held entry named in `behind` (main is linear).
- `stale`: not a fast-forward of main any more; the next tick drops it.

## `aiq land <rev>`

Queues a commit that is a fast-forward of main, then runs one tick. Answers
with that commit's state: `published`, `held` (with `paths`) or `behind`.
`queued` is false when it was already in the queue.

- Already on main: exit 6.
- Not a fast-forward of main: exit 4, `NOT_FAST_FORWARD`.
- Not a commit: exit 3.

## `aiq tick`

One pass, then exit:

1. The queue, oldest first. Each entry (`results`) is `published`, `done`
   (already on main), `dropped` (no longer a fast-forward), `held` or `behind`.
2. Integration (when the repository has an ait tracker): every issue in
   review, in ait's order (`issues`), with at most one gate per tick.

Nothing in the queue and no issue in review: exit 6.

JSON: `{"main", "results": [...], "issues": [{"issue", "state", "reason", ...}]}`.
Issue states:

- `published`: merged, gated, on main, done in ait; its task worktree and
  branch are removed (`cleanup` lists anything kept, and why).
- `queued`: gated green; its merge waits in the publish queue (`held` says
  why, e.g. your edit on a path it changes) and is closed once it lands.
- `done`: its `Issue-ID` merge was already on main; aiq closed it in ait.
- `refused`: rework needed (`cause` `gate-red` or `conflict`). The issue goes
  `ready` with the reason (`to`), or `blocked` with ` wake: owner` on the
  second refusal for the same cause or the third in all. Same note text as
  today's scripts: `finish refused [<cause>]: ...`.
- `held`: the proof does not hold (criteria not checked or without evidence,
  no `test:` key, a `commit:` key not on the branch, the evidence check
  failed, or a cited test did not pass in this gate). It stays in review with
  one `finish held: ...` note per distinct reason; not counted as a refusal.
- `waiting`: not integrable yet (open review, no review, a review closed by
  the submitter, the branch moved since it was submitted, ait's own
  blockers); nothing is written.
- `error`: something failed for this issue only (`reason`, `next`).

## `aiq run [--interval <s>] [--ticks <n>]`

A tick every `tick_seconds` (or `--interval`) until stopped, or `--ticks`
times. One `aiq run` per repository (an OS lock on
`<git-common-dir>/aiq/run.lock`; a second one exits 5). Prints each tick as it
runs (`--json`: one `{"tick", "pass"}` line per tick).

## Integration (S2)

An issue in review is integrated when its authority holds, read from ait
each time: a `submitted <sha>` note from its claim generation; every review
done, by a session other than the submitter's; `task/<ID>` still at that
commit (or with only clean merges of main on top); no ait blocker. Then:

1. Its criteria must prove it: all checked, all with evidence, at least one
   `test:<name>`; every `commit:<sha>` must be on the branch.
2. `git merge-tree` merges the tip with main (a conflict is a rework
   refusal; no gate is spent). `git commit-tree` makes `Merge <ID>: <title>`
   with main as first parent; the body is the proof (criteria with evidence,
   reviews with who closed them), the last paragraph `Issue-ID: <ID>`. The
   task branch is not changed.
3. The gate worktree is put on that commit (`checkout --detach --force`,
   `clean -ffd`; ignored build output is kept). `evidence_check`, if set,
   then `gate` run there with `GATE_RESULTS_DIR` (a fresh folder; the gate
   writes `passed-tests.txt`, optionally `failed-tests.txt`),
   `GATE_CITED_TESTS` (the cited tests, space-separated), `AIQ_ISSUE`,
   `AIQ_BASE`, `AIQ_TIP`. Exit 0 is green. Logs and results are kept under
   `<git-common-dir>/aiq/runs/`.
4. After green, everything is read again: the authority, the criteria, and
   each `test:` key must be in `passed-tests.txt`. If main moved meanwhile, it
   merges and gates again (three gates at most per tick); main going
   backwards refuses.
5. The merge goes through the publish queue (the S1 rule), then
   `ait done <ID> --summary <proof>` and the cleanup. If any step after the
   publish stops, the next tick finds the `Issue-ID` merge on main and only
   closes and cleans up.

Every transition is appended to `<git-common-dir>/aiq/events.jsonl` (moved
into aiq.db in S3). One integration at a time per repository
(`<git-common-dir>/aiq/gate.lock`).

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
