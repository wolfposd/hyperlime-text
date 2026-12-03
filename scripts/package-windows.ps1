# Build Hyperlime and package it for Windows into target\dist\:
#   hyperlime-VERSION-windows-x86_64.zip   (portable)
#   hyperlime-VERSION-windows-x86_64.msi   (WiX v4: `dotnet tool install --global wix`)
#
# Code signing happens only when the environment provides a certificate
# (the release workflow passes repository secrets):
#   WINDOWS_CERTIFICATE           base64 of a .pfx
#   WINDOWS_CERTIFICATE_PASSWORD  its password
# signtool comes with the Windows SDK (present on GitHub's runners).
param([switch]$NoBuild)
$ErrorActionPreference = "Stop"

$Root = Resolve-Path (Join-Path $PSScriptRoot "..")
Set-Location $Root

if (-not $NoBuild) {
    cargo build --profile dist-release -p hyperlime -p hl-hlime
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
}

$Version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$Bin = Join-Path $Root "target\dist-release"
$Dist = Join-Path $Root "target\dist"
$Work = Join-Path $Root "target\package-windows"
Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $Dist, $Work | Out-Null

function Sign-File($Path) {
    if (-not $env:WINDOWS_CERTIFICATE) { return }
    $pfx = Join-Path $Work "cert.pfx"
    [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERTIFICATE))
    $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
        Sort-Object FullName -Descending | Select-Object -First 1
    & $signtool.FullName sign /fd SHA256 /td SHA256 /tr http://timestamp.digicert.com `
        /f $pfx /p $env:WINDOWS_CERTIFICATE_PASSWORD $Path
    if ($LASTEXITCODE -ne 0) { throw "signing $Path failed" }
    Remove-Item $pfx
}

Sign-File (Join-Path $Bin "hyperlime.exe")
Sign-File (Join-Path $Bin "hlime.exe")

# --- zip
$ZipRoot = Join-Path $Work "hyperlime-$Version"
New-Item -ItemType Directory -Force $ZipRoot | Out-Null
Copy-Item (Join-Path $Bin "hyperlime.exe"), (Join-Path $Bin "hlime.exe"), LICENSE, README.md $ZipRoot
$Zip = Join-Path $Dist "hyperlime-$Version-windows-x86_64.zip"
Remove-Item $Zip -ErrorAction SilentlyContinue
Compress-Archive -Path $ZipRoot -DestinationPath $Zip
Write-Host "built $Zip"

# --- msi
if (Get-Command wix -ErrorAction SilentlyContinue) {
    $Ico = Join-Path $Work "hyperlime.ico"
    # A PNG-in-ICO icon (Windows Vista and later read these).
    $png = [IO.File]::ReadAllBytes((Join-Path $Root "assets\icons\hyperlime-256.png"))
    $ms = New-Object IO.MemoryStream
    $w = New-Object IO.BinaryWriter($ms)
    $w.Write([UInt16]0); $w.Write([UInt16]1); $w.Write([UInt16]1)
    $w.Write([Byte]0); $w.Write([Byte]0); $w.Write([Byte]0); $w.Write([Byte]0)
    $w.Write([UInt16]1); $w.Write([UInt16]32); $w.Write([UInt32]$png.Length); $w.Write([UInt32]22)
    $w.Write($png); $w.Flush()
    [IO.File]::WriteAllBytes($Ico, $ms.ToArray())
    $Msi = Join-Path $Dist "hyperlime-$Version-windows-x86_64.msi"
    wix build packaging\windows\hyperlime.wxs -arch x64 -o $Msi `
        -d Version=$Version -d BinDir=$Bin -d SourceDir=$Root -d Icon=$Ico
    if ($LASTEXITCODE -ne 0) { throw "wix build failed" }
    Sign-File $Msi
    Write-Host "built $Msi"
} else {
    Write-Host "wix not found (dotnet tool install --global wix): no .msi"
}
