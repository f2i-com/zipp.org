<#
.SYNOPSIS
  Builds the core `zipp.exe` runtime and all 7 modular dynamic plugins
  (`lua`, `typescript`, `node`, `php`, `rust`, `python`, `gpu`) into
  `target\release\` and generates the verified `plugins\plugins.sha256` manifest.

.EXAMPLE
  .\tools\build_all.ps1            # Fast build (core + all 7 plugins + manifest)
  .\tools\build_all.ps1 -NoGpu     # Skip optional wgpu WebGPU accelerator plugin
  .\tools\build_all.ps1 -Pgo       # PGO+PGSO core build + all 7 plugins + manifest
#>
param(
    [switch]$Pgo,
    [switch]$NoGpu,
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

    $pluginPkgs = @(
        "-p", "zipp-lang-lua",
        "-p", "zipp-lang-ts",
        "-p", "zipp-plugin-node",
        "-p", "zipp-lang-rust",
        "-p", "zipp-lang-php",
        "-p", "zipp-lang-python"
    )
    $pluginDlls = @(
        "zipp_lang_lua.dll",
        "zipp_lang_ts.dll",
        "zipp_plugin_node.dll",
        "zipp_lang_rust.dll",
        "zipp_lang_php.dll",
        "zipp_lang_python.dll"
    )
    if (-not $NoGpu) {
        $pluginPkgs += @("-p", "zipp-plugin-gpu")
        $pluginDlls += "zipp_plugin_gpu.dll"
    }

    Write-Output "=== Building modular dynamic plugins ($($pluginDlls.Count) plugins) ==="
    Push-Location $RepoRoot
    try {
        cargo build --release @pluginPkgs
        if ($LASTEXITCODE -ne 0) { throw "Plugins build failed" }
    } finally { Pop-Location }

    foreach ($dll in $pluginDlls) {
        Copy-Item (Join-Path $effectiveTarget "release\$dll") (Join-Path $OutPlugins $dll) -Force
    }

    Write-Output "=== Generating plugins\plugins.sha256 manifest ==="
    $zippExe = Join-Path $OutRelease "zipp.exe"
    $manifestText = & $zippExe plugin manifest $OutPlugins
    if ($LASTEXITCODE -ne 0) { throw "Manifest generation failed" }
    [System.IO.File]::WriteAllText(
        (Join-Path $OutPlugins "plugins.sha256"),
        (($manifestText -join "`n") + "`n"),
        [System.Text.UTF8Encoding]::new($false)
    )

    Write-Output "`n=== Installed Artifacts ==="
    $coreSz = (Get-Item $zippExe).Length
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
