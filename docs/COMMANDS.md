# aiq commands

What is built today (slice S1 of the design). Every command takes `--json`,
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

The other keys of the design (`gate`, `batch_max`, `workers`, `peak_hours`,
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

One pass over the queue, oldest first. Each entry is `published`, `done`
(already on main), `dropped` (no longer a fast-forward), `held` or `behind`.
Empty queue: exit 6.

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
