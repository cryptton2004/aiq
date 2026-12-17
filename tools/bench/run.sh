#!/usr/bin/env bash
# Builds, then times the whole test suite once and lists the slowest
# scenarios. Output goes to tmp/bench/ in the repository.
set -euo pipefail
out=/work/tmp/bench
mkdir -p "$out"
install -m 755 "$AIT_EXE" /usr/local/bin/ait
export AIT_EXE=/usr/local/bin/ait
"$AIT_EXE" version --json
cargo build --all-targets --examples 2>&1 | tail -1
rm -f /target/tmp/scenario-times.txt
start=$(date +%s)
set +e
cargo test --all-targets 2>&1 | tee "$out/test.log" | grep -E "test result|FAILED|panicked"
set -e
echo "suite wall time: $(( $(date +%s) - start )) s" | tee "$out/summary.txt"
if [ -f /target/tmp/scenario-times.txt ]; then
  sort -rn /target/tmp/scenario-times.txt > "$out/scenario-times.txt"
  head -15 "$out/scenario-times.txt" | tee -a "$out/summary.txt"
fi
