# Prepare an internal test package from a clean, user-supplied engine.
# This does NOT collect the notices or source bundles needed for distribution.
$ErrorActionPreference = 'Stop'
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Target = $env:CARGO_TARGET_DIR
if (-not $Target) { $Target = Join-Path $env:LOCALAPPDATA 'shizhen-public-target' }
$Bin = Join-Path $Target 'release'
$Name = ([char]0x62FE).ToString() + [char]0x5E27
$Dest = Join-Path $Root "dist\$Name-rust-v2.2.0"
$Zip = "$Dest-win-x64.zip"
foreach ($path in @($Dest, $Zip, "$Zip.sha256")) {
    if (Test-Path -LiteralPath $path) { throw "Refusing to overwrite $path. Use a clean staging directory." }
}
$files = @{
    "$Name.exe" = "$Bin\shizhen.exe"
    "shizhen-cli.exe" = "$Bin\shizhen-cli.exe"
    "WebView2Loader.dll" = "$Bin\WebView2Loader.dll"
    "SKILL.md" = "$Root\rust\crates\shizhen-cli\SKILL.md"
    "LICENSE" = "$Root\LICENSE"
    "THIRD-PARTY.md" = "$Root\THIRD-PARTY.md"
    "engine\yt-dlp.exe" = "$Root\engine\yt-dlp.exe"
    "engine\qjs.exe" = "$Root\engine\qjs.exe"
    "engine\ffmpeg.exe" = "$Root\engine\ffmpeg.exe"
}
foreach ($file in $files.Values) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing $file" }
}
$Runtime = Get-Item -LiteralPath "$Root\engine\_internal" -Force
if (-not $Runtime.PSIsContainer -or ($Runtime.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
    (Get-ChildItem -LiteralPath $Runtime.FullName -Recurse -Force -Attributes ReparsePoint)) {
    throw "Use a clean yt-dlp runtime directory without links."
}
New-Item -ItemType Directory -Path "$Dest\engine" | Out-Null
foreach ($entry in $files.GetEnumerator()) {
    Copy-Item -LiteralPath $entry.Value -Destination (Join-Path $Dest $entry.Key)
}
Copy-Item -LiteralPath $Runtime.FullName -Destination "$Dest\engine" -Recurse
Set-Content -LiteralPath "$Dest\LOCAL-TEST-ONLY.txt" -Value "Internal verification copy. Do not redistribute." -Encoding ASCII
Add-Type -AssemblyName System.IO.Compression.FileSystem
[IO.Compression.ZipFile]::CreateFromDirectory($Dest, $Zip, [IO.Compression.CompressionLevel]::Optimal, $true)
$Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Zip).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$Zip.sha256", "$Hash  $([IO.Path]::GetFileName($Zip))" + [char]10, [Text.UTF8Encoding]::new($false))
Write-Host "Local verification only: $Zip"
