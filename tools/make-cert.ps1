<#
.SYNOPSIS
Makes the TLS certificate for `aiq serve --lan` (ECDSA P-256, self-signed,
valid 10 years) and prints its fingerprint.

.EXAMPLE
powershell -File tools\make-cert.ps1
powershell -File tools\make-cert.ps1 -Dir D:\aiq-tls -Force

Default folder: <AIQ_HOME>\tls, where aiq looks for cert.pem and key.pem
(AIQ_HOME is %LOCALAPPDATA%\aiq unless set). An existing certificate and key
are kept unless -Force is given. Uses the openssl.exe that ships with Git for
Windows. Works in Windows PowerShell 5.1 and PowerShell 7.
#>
param(
    [string]$Dir = "",
    [switch]$Force,
    [string]$Name = "aiq-host"
)
# Not "Stop": Windows PowerShell 5.1 turns any line a native program writes
# on stderr into a terminating error. Every step checks its own result.
$ErrorActionPreference = "Continue"

function Fail([string]$msg, [int]$code = 1) {
    [Console]::Error.WriteLine("make-cert: $msg")
    exit $code
}

function Run-Native([string]$exe, [string[]]$argv) {
    $out = & $exe @argv 2>&1 | ForEach-Object { "$_" }
    return $out
}

function Find-OpenSsl {
    $cmd = Get-Command openssl.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $roots = @()
    if ($env:ProgramFiles) { $roots += (Join-Path $env:ProgramFiles "Git") }
    if (${env:ProgramFiles(x86)}) { $roots += (Join-Path ${env:ProgramFiles(x86)} "Git") }
    if ($env:LOCALAPPDATA) { $roots += (Join-Path $env:LOCALAPPDATA "Programs\Git") }
    $git = Get-Command git.exe -ErrorAction SilentlyContinue
    if ($git) {
        $roots += (Split-Path (Split-Path $git.Source -Parent) -Parent)
        $roots += (Split-Path (Split-Path (Split-Path $git.Source -Parent) -Parent) -Parent)
    }
    foreach ($r in $roots) {
        foreach ($sub in @("usr\bin\openssl.exe", "mingw64\bin\openssl.exe")) {
            $p = Join-Path $r $sub
            if (Test-Path -LiteralPath $p) { return $p }
        }
    }
    return $null
}

$openssl = Find-OpenSsl
if (-not $openssl) {
    Fail "openssl.exe not found. Install Git for Windows (it ships openssl in usr\bin) or add openssl to PATH."
}

if (-not $Dir) {
    $home_ = $env:AIQ_HOME
    if (-not $home_) {
        if (-not $env:LOCALAPPDATA) { Fail "neither AIQ_HOME nor LOCALAPPDATA is set; give -Dir" 2 }
        $home_ = Join-Path $env:LOCALAPPDATA "aiq"
    }
    $Dir = Join-Path $home_ "tls"
}

$cert = Join-Path $Dir "cert.pem"
$key = Join-Path $Dir "key.pem"
if (-not $Force -and ((Test-Path -LiteralPath $cert) -or (Test-Path -LiteralPath $key))) {
    Fail ("$cert or $key already exists; pass -Force to replace them " +
        "(then restart aiq serve --lan; browsers will ask to trust the new certificate)")
}

New-Item -ItemType Directory -Force -Path $Dir -ErrorAction SilentlyContinue | Out-Null
if (-not (Test-Path -LiteralPath $Dir)) { Fail "cannot create the folder $Dir" }
if ($Force) {
    Remove-Item -LiteralPath $cert, $key -Force -ErrorAction SilentlyContinue
}

# Keep Git's MSYS openssl from rewriting /CN=... as a Windows path.
$env:MSYS_NO_PATHCONV = "1"
$env:MSYS2_ARG_CONV_EXCL = "*"
$log = Run-Native $openssl @(
    "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
    "-nodes", "-sha256", "-days", "3650", "-subj", "/CN=$Name",
    "-keyout", $key, "-out", $cert)
$ok = ($LASTEXITCODE -eq 0) -and (Test-Path -LiteralPath $cert) -and (Test-Path -LiteralPath $key)
if (-not $ok) {
    $log | ForEach-Object { [Console]::Error.WriteLine($_) }
    Remove-Item -LiteralPath $cert, $key -Force -ErrorAction SilentlyContinue
    Fail "openssl failed (output above); nothing was kept"
}

# The key stays readable by the current user only.
$null = Run-Native "icacls.exe" @($key, "/inheritance:r", "/grant:r", "$($env:USERNAME):(R,W)")
if ($LASTEXITCODE -ne 0) {
    Write-Warning "could not restrict the key file permissions (icacls failed)"
}

$line = Run-Native $openssl @("x509", "-in", $cert, "-noout", "-fingerprint", "-sha256") |
    Where-Object { $_ -match "=" } | Select-Object -First 1
$fp = (($line -split "=", 2)[1] -replace ":", "").Trim().ToLowerInvariant()
Write-Output "certificate: $cert"
Write-Output "key:         $key  (keep it on this PC only)"
Write-Output "fingerprint: sha256:$fp"
Write-Output ""
Write-Output "Next: aiq remote add <device name>, then aiq serve --lan"
