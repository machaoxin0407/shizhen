# Sign only the versioned Windows portable ZIP in the supplied release directory.
param([string]$Directory = (Join-Path $PSScriptRoot "..\..\dist"))
$ErrorActionPreference = "Stop"
$Name = "Shizhen.GitHub.Release.v1"
$Public = (Get-Content -LiteralPath "$PSScriptRoot\..\apps\shizhen-desktop\src\release-public.hex" -Raw).Trim()
$Manifest = (Resolve-Path -LiteralPath (Join-Path $Directory "update.json")).Path
$Release = Get-Content -Raw -Encoding UTF8 -LiteralPath $Manifest | ConvertFrom-Json
if ($Release.tag_name -cnotmatch '^v[0-9]+\.[0-9]+\.[0-9]+$' -or $Release.assets.Count -ne 1) { throw "Bad manifest" }
$FileName = "shizhen-$($Release.tag_name)-windows-x64.zip"
$Asset = $Release.assets[0]
$Zip = Get-Item -LiteralPath (Join-Path $Directory $FileName)
$Hash = (Get-FileHash -LiteralPath $Zip.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
if ($FileName -cne $Asset.name -or $Zip.Length -ne $Asset.size -or "sha256:$Hash" -cne $Asset.digest) {
    throw "Release file does not match update.json"
}
if (-not [Security.Cryptography.CngKey]::Exists($Name)) { throw "No signing key in the current Windows profile" }
$Key = [Security.Cryptography.CngKey]::Open($Name)
try {
    $Actual = [BitConverter]::ToString($Key.Export([Security.Cryptography.CngKeyBlobFormat]::EccPublicBlob)).Replace("-","").ToLowerInvariant()
    if ($Public -cne $Actual) { throw "Signing key does not match desktop public key" }
    $Signer = [Security.Cryptography.ECDsaCng]::new($Key)
    try {
        $Message = [Text.Encoding]::UTF8.GetBytes("$FileName`n$($Zip.Length)`n$Hash`n")
        $Algorithm = [Security.Cryptography.HashAlgorithmName]::SHA256
        $Signature = $Signer.SignData($Message, $Algorithm)
        if (-not $Signer.VerifyData($Message, $Signature, $Algorithm)) { throw "Signature check failed" }
        $Release | Add-Member -NotePropertyName signature -NotePropertyValue ([BitConverter]::ToString($Signature).Replace("-","").ToLowerInvariant()) -Force
        [IO.File]::WriteAllText($Manifest, ($Release | ConvertTo-Json -Depth 5) + "`n", [Text.UTF8Encoding]::new($false))
    } finally { $Signer.Dispose() }
} finally { $Key.Dispose() }
Write-Host "Signed and verified $FileName"
