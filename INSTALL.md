# Installing aiq

aiq runs on Windows (it is also built and tested on Linux). You need Rust
(stable, from https://rustup.rs) and git 2.36 or newer.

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

Nothing in the repository changes until you run `aiq land`. To remove aiq:
`git worktree remove <worktrees>/gate`, and delete any `refs/aiq/*` refs with
`git update-ref -d`.

## Quality gate

```
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets
```
