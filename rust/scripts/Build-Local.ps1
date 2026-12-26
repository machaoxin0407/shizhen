param([switch]$DebugBuild)
$ErrorActionPreference = "Stop"
$Root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
if (-not $env:CARGO_TARGET_DIR) {
    $env:CARGO_TARGET_DIR = Join-Path $env:LOCALAPPDATA "shizhen-public-target"
}
$env:PATH = "$env:USERPROFILE\.cargo\bin;$Root\.build\mingw\mingw64\bin;$env:PATH"
$Profile = if ($DebugBuild) { "debug" } else { "release" }
$Options = @("build", "--locked", "--manifest-path", "$Root\rust\Cargo.toml", "--workspace", "--bins")
if (-not $DebugBuild) { $Options += @("--release", "--features", "shizhen-desktop/custom-protocol") }

# Avoid embedding the developer's home and project paths in Rust diagnostics.
$Before = $env:CARGO_ENCODED_RUSTFLAGS
try {
    if (-not $DebugBuild) {
        if ($Before -or $env:RUSTFLAGS) { throw "Use a clean shell without custom Rust flags for this release build." }
        $env:CARGO_ENCODED_RUSTFLAGS = @(
            "--remap-path-prefix=$env:USERPROFILE=/home/build",
            "--remap-path-prefix=$Root=/src/shizhen",
            "--remap-path-prefix=$env:CARGO_TARGET_DIR=/build"
        ) -join [char]31
    }
    & cargo @Options
    if ($LASTEXITCODE -ne 0) { throw "Cargo build failed" }
} finally { $env:CARGO_ENCODED_RUSTFLAGS = $Before }

$Bin = Join-Path $env:CARGO_TARGET_DIR $Profile
$Loader = Get-ChildItem -LiteralPath "$Bin\build" -Recurse -Filter WebView2Loader.dll |
    Where-Object { $_.FullName -like "*\x64\WebView2Loader.dll" } |
    Select-Object -First 1
if ($Loader) { Copy-Item -LiteralPath $Loader.FullName -Destination "$Bin\WebView2Loader.dll" -Force }
if (-not (Test-Path -LiteralPath "$Bin\WebView2Loader.dll")) { throw "x64 WebView2Loader.dll missing" }
Write-Host "Built shizhen.exe and shizhen-cli.exe in $Bin"
