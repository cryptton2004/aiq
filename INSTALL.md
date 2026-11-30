# Installing aiq

aiq runs on Windows (it is also built and tested on Linux). You need Rust
(stable, from https://rustup.rs) and git 2.38 or newer (for `git merge-tree --write-tree`).

## Build

```powershell
.\build.ps1            # release build, copies aiq.exe to the repository root
.\build.ps1 -Gate      # run fmt, clippy and the tests first
.\build.ps1 -Dest D:\code\my-game\tools\aiq\aiq.exe
```

`-Jobs` sets build parallelism (default: half the CPU cores).

## Use it in a repository

1. Put `aiq.exe` somewhere on the PATH, or in the repository's `tools/aiq/`
   (git-ignored there).
2. Optional: add `tools/aiq/default.cfg` (copy this repository's
   `default.cfg`). With no file, every default applies.
3. From the repository: `aiq install`. It adds `../<repo>.worktrees/gate`
   and leaves your checkout on main.
4. `aiq status` shows the queue.
5. For integration, set `gate` (and `ait` unless `AIT_EXE` or PATH has it)
   in the config, then `aiq tick` once, or `aiq run` to keep going.
6. `aiq project add .` registers the repository, so the one `aiq run` on this
   PC serves it. `aiq install` prints the PowerShell line that starts
   `aiq run` at log on through Task Scheduler; run it once.
7. To have aiq build ready issues, set `engine.claude` (and `resume.claude`)
   as in `default.cfg`, and `workers`. The engine runs as you, so it uses your
   own `claude` login. Leave it unset to keep building by hand.
   Then run `aiq boot-cost` once on this PC: it tells you how many tokens a
   worker pays before reading its task. `boot_budget` (a bit above that)
   makes `aiq status` tell you if it grows.
   Reviews run on the same engine with another model (`tier.deep`, opus, by
   default), so a build is never reviewed by its own model.
8. Optional, the gate canary: commit a change the gate must fail (a broken
   test) on a side branch, tag it (`git tag aiq-canary <sha>`), and set
   `canary_commit = aiq-canary`. aiq then runs the gate on it once a day and
   tells you in `aiq status` if the gate ever passes it.

9. `aiq serve` starts the dashboard at http://127.0.0.1:7420/ (only this
   PC can reach it); stop it with Ctrl+C. `--port <n>` picks another port.
   To show money next to tokens, set your prices once, e.g.
   `aiq price sonnet 3 15` and `aiq price opus 15 75` (per million tokens).

aiq can build itself the same way: this repository's `tools/aiq/default.cfg`
runs `tools/aiq/gate.ps1` (the quality gate below) as its gate and protects
the gate, the tests, the config and the dependency list. To use it, run
`ait init` here, set `AIT_EXE` where `aiq run` starts, `aiq project add .`,
and set an `engine.` line when you want workers.

aiq keeps its shared state in `AIQ_HOME` (default `%LOCALAPPDATA%\aiq`).

Nothing in the repository changes until you run `aiq land`. To remove aiq:
`git worktree remove <worktrees>/gate`, delete any `refs/aiq/*` refs with
`git update-ref -d`, unregister the scheduled task, and delete `AIQ_HOME`.

## Quality gate

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```

The integration scenarios (tests/integrate.rs) drive the real ait: set
`AIT_EXE` to an ait binary (issue-tracker's `target/release/ait.exe`) before
`cargo test`. Without it they fail and say so. `.\build.ps1 -Gate` sets it
by itself to the sibling `..\issue-tracker\target\release\ait.exe` when it is
unset, and stops with a clear message if that file does not exist.
