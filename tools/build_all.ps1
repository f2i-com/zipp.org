<#
.SYNOPSIS
  Builds the core `zipp.exe` runtime and all modular dynamic plugins
  (`lua`, `typescript`, `node`, `php`, `rust`, `python`) into `target\release\`.

.EXAMPLE
  .\tools\build_all.ps1            # Fast build (core + all plugins)
  .\tools\build_all.ps1 -Pgo       # PGO+PGSO core build + all plugins
#>
param(
    [switch]$Pgo,
    [switch]$SkipHeavyPlugins,
    [string]$TargetDir = ""
)

$ErrorActionPreference = "Stop"
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$OutRelease = Join-Path $RepoRoot "target\release"
$OutPlugins = Join-Path $OutRelease "plugins"
New-Item -ItemType Directory -Force -Path $OutPlugins | Out-Null

$prevTarget = $env:CARGO_TARGET_DIR
if ($TargetDir -ne "") {
    $env:CARGO_TARGET_DIR = $TargetDir
}
$effectiveTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $RepoRoot "target" }

try {
    if ($Pgo) {
        & (Join-Path $PSScriptRoot "pgo_build.ps1") -OutBin (Join-Path $OutRelease "zipp.exe")
        if ($LASTEXITCODE -ne 0) { throw "PGO build failed" }
    } else {
        Write-Output "=== Building core zipp.exe ==="
        Push-Location $RepoRoot
        try {
            cargo build --release -p zipp-cli
            if ($LASTEXITCODE -ne 0) { throw "Core zipp-cli build failed" }
        } finally { Pop-Location }
        $srcBin = Join-Path $effectiveTarget "release\zipp.exe"
        if ($srcBin -ne (Join-Path $OutRelease "zipp.exe")) {
            Copy-Item $srcBin (Join-Path $OutRelease "zipp.exe") -Force
        }
    }

    Write-Output "=== Building zero-VM-duplication plugins (lua, typescript, node) ==="
    Push-Location $RepoRoot
    try {
        cargo build --release -p zipp-lang-lua -p zipp-lang-ts -p zipp-plugin-node
        if ($LASTEXITCODE -ne 0) { throw "Core plugins build failed" }
    } finally { Pop-Location }
    foreach ($dll in @("zipp_lang_lua.dll", "zipp_lang_ts.dll", "zipp_plugin_node.dll")) {
        Copy-Item (Join-Path $effectiveTarget "release\$dll") (Join-Path $OutPlugins $dll) -Force
    }

    if (-not $SkipHeavyPlugins) {
        Write-Output "=== Building full language frontend plugins (php, rust, python) ==="
        foreach ($pkg in @("zipp-lang-php", "zipp-lang-rust", "zipp-lang-python")) {
            $manifest = Join-Path $RepoRoot "plugins\$pkg\Cargo.toml"
            Copy-Item (Join-Path $RepoRoot "Cargo.lock") (Join-Path $RepoRoot "plugins\$pkg\Cargo.lock") -Force
            Write-Output "  -> $pkg"
            cargo build --release --manifest-path $manifest
            if ($LASTEXITCODE -ne 0) { throw "Failed building $pkg" }
            $dll = $pkg.Replace("-", "_") + ".dll"
            Copy-Item (Join-Path $effectiveTarget "release\$dll") (Join-Path $OutPlugins $dll) -Force
        }
    }

    Write-Output "`n=== Installed Artifacts ==="
    $coreSz = (Get-Item (Join-Path $OutRelease "zipp.exe")).Length
    Write-Output ("  zipp.exe : {0:N2} MB" -f ($coreSz / 1MB))
    Get-ChildItem $OutPlugins -Filter *.dll | Sort-Object Name | ForEach-Object {
        Write-Output ("  plugins\{0,-22} : {1,8:N1} KB" -f $_.Name, ($_.Length / 1KB))
    }
} finally {
    if ($null -eq $prevTarget) {
        Remove-Item Env:CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    } else {
        $env:CARGO_TARGET_DIR = $prevTarget
    }
}
