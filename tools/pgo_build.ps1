<#
.SYNOPSIS
  Four-stage PGO + PGSO release build for zipp_redeveloped.
  Uses LLVM instrumentation PGO trained on the fair, non-benchmark corpus
  (`bench/pgo-training/*.js`, both JIT and interpreter passes) combined with
  LLVM PGSO (Profile-Guided Size Optimization) to compile cold subsystems
  (`codegen/`, `parse/`, `compile/`, `temporal/`, `intl/`, `bytecode_codec`)
  for minimal size while keeping hot VM/GC/dispatch/helper paths at full -O3.

.EXAMPLE
  .\tools\pgo_build.ps1
  .\tools\pgo_build.ps1 -ReuseProfile -PgsoMode aggressive -Cutoff 999000
#>
param(
    [ValidateSet("cold", "balanced", "force-pgso", "aggressive", "off")]
    [string]$PgsoMode = "cold",
    [int]$Cutoff = 950000,
    [int]$InlineThreshold = 40,
    [int]$InlineHintThreshold = 40,
    [int]$HotCallsiteThreshold = 600,
    [int]$LocallyHotThreshold = 200,
    [int]$ColdCallsiteThreshold = 0,
    [string]$Profile = "release-s",
    [switch]$ReuseProfile,
    [string]$OutBin = "E:\repos\zipp_redeveloped\target\release\zipp.exe",
    [string]$WorkDir = "C:\Users\User\AppData\Local\Temp\zipp_redev_pgo"
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Triple = "x86_64-pc-windows-msvc"
$Sysroot = (rustc --print sysroot).Trim()
$LlvmProfdata = Join-Path $Sysroot "lib\rustlib\$Triple\bin\llvm-profdata.exe"
if (-not (Test-Path $LlvmProfdata)) {
    throw "llvm-profdata.exe not found at $LlvmProfdata (install rustup component llvm-tools)"
}

$ProfRawDir = Join-Path $WorkDir "profraw"
$MergedProf = Join-Path $WorkDir "merged.profdata"
$TargetDirGen = Join-Path $WorkDir "target-gen"
$TargetDirUse = Join-Path $WorkDir "target-use"
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null

$sep = [char]0x1f

if (-not $ReuseProfile -or -not (Test-Path $MergedProf)) {
    Write-Output "=== Stage 1/4: Building PGO-instrumented zipp.exe ==="
    if (Test-Path $ProfRawDir) { Remove-Item -Recurse -Force $ProfRawDir }
    New-Item -ItemType Directory -Force -Path $ProfRawDir | Out-Null

    $env:CARGO_TARGET_DIR = $TargetDirGen
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        "-Cprofile-generate=$ProfRawDir",
        "-Ctarget-cpu=x86-64"
    ) -join $sep

    Push-Location $RepoRoot
    try {
        cargo build --release -p zipp-cli --target $Triple
        if ($LASTEXITCODE -ne 0) { throw "Stage 1 instrumented build failed" }
    } finally {
        Pop-Location
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
    }

    $InstrBin = Join-Path $TargetDirGen "$Triple\release\zipp.exe"
    if (-not (Test-Path $InstrBin)) { throw "Instrumented binary missing: $InstrBin" }

    Write-Output "=== Stage 2/4: Training on fair PGO corpus (JIT + interpreter passes) ==="
    $TrainingFiles = Get-ChildItem (Join-Path $RepoRoot "bench\pgo-training") -Filter *.js | Sort-Object Name
    if ($TrainingFiles.Count -eq 0) { throw "No training files found in bench\pgo-training" }

    # Pass 1: Normal JIT execution
    $idx = 0
    foreach ($f in $TrainingFiles) {
        $idx++
        $env:LLVM_PROFILE_FILE = Join-Path $ProfRawDir ("jit_{0:D2}_%p.profraw" -f $idx)
        Remove-Item Env:ZIPP_NOJIT -ErrorAction SilentlyContinue
        Write-Output ("  [JIT    {0}/{1}] {2}" -f $idx, $TrainingFiles.Count, $f.Name)
        & $InstrBin js --pgo-training $f.FullName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Training failed (JIT) on $($f.Name)" }
    }

    # Pass 2: Interpreter-only execution (ensures dispatch handlers stay hot)
    $idx = 0
    foreach ($f in $TrainingFiles) {
        $idx++
        $env:LLVM_PROFILE_FILE = Join-Path $ProfRawDir ("interp_{0:D2}_%p.profraw" -f $idx)
        $env:ZIPP_NOJIT = "1"
        Write-Output ("  [INTERP {0}/{1}] {2}" -f $idx, $TrainingFiles.Count, $f.Name)
        & $InstrBin js --pgo-training $f.FullName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Training failed (INTERP) on $($f.Name)" }
    }
    Remove-Item Env:ZIPP_NOJIT -ErrorAction SilentlyContinue
    Remove-Item Env:LLVM_PROFILE_FILE -ErrorAction SilentlyContinue

    Write-Output "=== Stage 3/4: Merging profiles with llvm-profdata ==="
    $raws = (Get-ChildItem $ProfRawDir -Filter *.profraw).FullName
    if ($raws.Count -eq 0) { throw "No .profraw files generated!" }
    & $LlvmProfdata merge -o $MergedProf @raws
    if ($LASTEXITCODE -ne 0) { throw "llvm-profdata merge failed" }
    $psz = [math]::Round((Get-Item $MergedProf).Length / 1KB, 1)
    Write-Output "  Merged $($raws.Count) raw profiles -> $MergedProf ($psz KB)"
} else {
    Write-Output "=== Reusing existing merged profile: $MergedProf ==="
}

Write-Output "=== Stage 4/4: Building PGO+PGSO optimized zipp.exe (Profile=$Profile, PgsoMode=$PgsoMode, Cutoff=$Cutoff, Inline=$InlineThreshold, Hot=$HotCallsiteThreshold) ==="
# The CLI build script verifies the declared profile against the bytes
# passed to rustc. Use the same absolute path for both consumers.
$MergedProf = (Resolve-Path -LiteralPath $MergedProf).Path
$ProfileHash = (Get-FileHash -LiteralPath $MergedProf -Algorithm SHA256).Hash.ToLowerInvariant()
$PreviousHash = $env:ZIPP_PGO_PROFILE_SHA256
if ($PreviousHash -and $PreviousHash -ne $ProfileHash) {
    throw "ZIPP_PGO_PROFILE_SHA256 does not match $MergedProf"
}
$flags = @(
    "-Cprofile-use=$MergedProf",
    "-Ctarget-cpu=x86-64",
    "-Cllvm-args=-disable-icp"
)
if ($PgsoMode -eq "cold") {
    $flags += "-Cllvm-args=-pgso=true"
    $flags += "-Cllvm-args=-optsize-jump-table-density=10"
    $flags += "-Cllvm-args=-unroll-optsize-threshold=60"
} elseif ($PgsoMode -eq "force-pgso") {
    $flags += "-Cllvm-args=-force-pgso=true"
    $flags += "-Cllvm-args=-pgso=true"
    $flags += "-Cllvm-args=-pgso-cold-code-only=false"
    $flags += "-Cllvm-args=-pgso-cold-code-only-for-instr-pgo=false"
    $flags += "-Cllvm-args=-pgso-cutoff-instr-prof=$Cutoff"
    $flags += "-Cllvm-args=-inline-threshold=$InlineThreshold"
    $flags += "-Cllvm-args=-inlinehint-threshold=$InlineHintThreshold"
    $flags += "-Cllvm-args=-hot-callsite-threshold=$HotCallsiteThreshold"
    $flags += "-Cllvm-args=-locally-hot-callsite-threshold=$LocallyHotThreshold"
    $flags += "-Cllvm-args=-inline-cold-callsite-threshold=$ColdCallsiteThreshold"
    $flags += "-Cllvm-args=-disable-tail-duplicate"
} elseif ($PgsoMode -eq "balanced" -or $PgsoMode -eq "aggressive") {
    $flags += "-Cllvm-args=-pgso=true"
    $flags += "-Cllvm-args=-pgso-cold-code-only=false"
    $flags += "-Cllvm-args=-pgso-cold-code-only-for-instr-pgo=false"
    $flags += "-Cllvm-args=-pgso-cutoff-instr-prof=$Cutoff"
    $flags += "-Cllvm-args=-inline-threshold=$InlineThreshold"
    $flags += "-Cllvm-args=-hot-callsite-threshold=$HotCallsiteThreshold"
    $flags += "-Cllvm-args=-locally-hot-callsite-threshold=$LocallyHotThreshold"
    $flags += "-Cllvm-args=-inline-cold-callsite-threshold=$ColdCallsiteThreshold"
}

$env:CARGO_TARGET_DIR = $TargetDirUse
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join $sep
Push-Location $RepoRoot
try {
    $env:ZIPP_PGO_PROFILE_SHA256 = $ProfileHash
    cargo build --profile $Profile -p zipp-cli --target $Triple
    if ($LASTEXITCODE -ne 0) { throw "Stage 4 PGO build failed" }
} finally {
    $env:ZIPP_PGO_PROFILE_SHA256 = $PreviousHash
    Pop-Location
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
}

$ProfileDir = if ($Profile -eq "release") { "release" } else { $Profile }
$BuiltBin = Join-Path $TargetDirUse "$Triple\$ProfileDir\zipp.exe"
$OutDir = Split-Path -Parent $OutBin
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
Copy-Item $BuiltBin $OutBin -Force
$sz = (Get-Item $OutBin).Length
Write-Output ("=== DONE: {0} ({1:N2} MB / {2:N0} bytes) ===" -f $OutBin, ($sz / 1MB), $sz)
