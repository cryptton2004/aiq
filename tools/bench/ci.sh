#!/usr/bin/env bash
# The Linux side of CI (.github/workflows/ci.yml), step for step: format,
# clippy, the example programs, the tests with the scenario budget
# enforced, then the slowest scenarios and the suite's wall time.
# Output: tmp/bench/ in the repository.
set -euo pipefail
out=/work/tmp/bench
mkdir -p "$out"
install -m 755 "$AIT_EXE" /usr/local/bin/ait
export AIT_EXE=/usr/local/bin/ait
step() { echo "== $1"; }
step "ait"
want="$(tr -d '[:space:]' < /work/tools/aiq/ait-version)"
have="v$("$AIT_EXE" version --json | sed -E 's/.*"version":"([^"]+)".*/\1/')"
if [ "$have" != "$want" ]; then
  echo "tmp/ait-linux/ait is ait $have; tools/aiq/ait-version pins $want: fetch that release's linux-x64 zip" >&2
  exit 1
fi
echo "ait $have"
step "format"; cargo fmt --all -- --check
step "clippy"; cargo clippy --all-targets --all-features -- -D warnings
step "examples"; cargo build --examples
step "tests"
rm -f /target/tmp/scenario-times.txt
start=$(date +%s)
set +e
cargo test --all-targets 2>&1 | tee "$out/test.log" | grep -E "test result|FAILED|panicked"
rc=${PIPESTATUS[0]}
set -e
echo "suite wall time: $(( $(date +%s) - start )) s" | tee "$out/summary.txt"
if [ -f /target/tmp/scenario-times.txt ]; then
  sort -rn /target/tmp/scenario-times.txt > "$out/scenario-times.txt"
  step "slowest scenarios"; head -10 "$out/scenario-times.txt" | tee -a "$out/summary.txt"
fi
exit "$rc"
