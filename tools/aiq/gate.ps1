<#
.SYNOPSIS
aiq's own gate, when aiq builds itself (design §16, item 22): the quality
gate of AGENTS.md section 5 on the tree aiq put in the gate worktree.

aiq runs it in the gate worktree with GATE_RESULTS_DIR set. It writes the
names of the tests that passed to passed-tests.txt and of those that failed
to failed-tests.txt there (as `<file>::<test>`, the key a criterion cites
as `test:<file>::<test>`), and exits 0 only when every step is green.

The scenarios drive the real ait: AIT_EXE must point at an ait binary in
the environment `aiq run` starts from. Builds use half the CPU cores.
#>
$ErrorActionPreference = "Continue"
$results = $env:GATE_RESULTS_DIR
if (-not $results) { $results = Join-Path (Get-Location) "tmp\gate-results" }
New-Item -ItemType Directory -Force -Path $results | Out-Null
$passed = Join-Path $results "passed-tests.txt"
$failed = Join-Path $results "failed-tests.txt"
# UTF-8 without a byte-order mark (Set-Content in PowerShell 5.1 adds one).
[IO.File]::WriteAllLines($passed, [string[]]@())
[IO.File]::WriteAllLines($failed, [string[]]@())

if (-not $env:AIT_EXE) {
    [Console]::Error.WriteLine("gate: AIT_EXE is not set; the scenarios need an ait binary")
    exit 2
}
$env:CARGO_BUILD_JOBS = "$([Math]::Max(1, [int][Math]::Floor([Environment]::ProcessorCount / 2)))"

function Step([string]$label, [string[]]$argv) {
    Write-Host "==> cargo $($argv -join ' ')"
    & cargo @argv
    if ($LASTEXITCODE -ne 0) {
        [Console]::Error.WriteLine("gate: $label failed (exit code $LASTEXITCODE)")
        exit 1
    }
}

Step "format check" @("fmt", "--all", "--", "--check")
Step "clippy" @("clippy", "--all-targets", "--all-features", "--", "-D", "warnings")

# Tests: every target, every test run even after a failure, each result
# line read for its name.
$file = "unit"
$ok = New-Object System.Collections.Generic.List[string]
$bad = New-Object System.Collections.Generic.List[string]
& cargo test --all-targets --no-fail-fast 2>&1 | ForEach-Object {
    $line = "$_"
    Write-Host $line
    if ($line -match 'Running (unittests )?\S*?([A-Za-z0-9_]+)\.rs') { $file = $Matches[2] }
    if ($line -match '^test (\S+) \.\.\. ok$') { $ok.Add("${file}::$($Matches[1])") }
    if ($line -match '^test (\S+) \.\.\. FAILED$') { $bad.Add("${file}::$($Matches[1])") }
}
$code = $LASTEXITCODE
[IO.File]::WriteAllLines($passed, [string[]]$ok.ToArray())
[IO.File]::WriteAllLines($failed, [string[]]$bad.ToArray())
if ($code -ne 0 -or $bad.Count -gt 0) {
    [Console]::Error.WriteLine("gate: $($bad.Count) test(s) failed")
    exit 1
}
exit 0
