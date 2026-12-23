# Fetch the WebView2 SDK files the Windows build needs into csrc/win/.
#
#   pwsh -NoProfile -File scripts\fetch-webview2-sdk.ps1 -Version <v> -Sha512 <base64>
#
# Both values come from nuget.org (package Microsoft.Web.WebView2, stable):
# the version, and the package's SHA-512 hash (base64, `packageHash` in the
# NuGet catalog). The download is refused if the hash does not match.
# The files are not committed (csrc/win/ is ignored); see csrc/win/README.md.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Sha512
)
$ErrorActionPreference = 'Stop'

if ($Version -notmatch '^\d+\.\d+\.\d+\.\d+$') { throw "not a stable WebView2 version: $Version" }

$pkg = Split-Path -Parent $PSScriptRoot
$win = Join-Path $pkg 'csrc\win'
$x64 = Join-Path $win 'x64'

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("webview2-sdk-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $tmp | Out-Null
try {
    $nupkg = Join-Path $tmp 'webview2.zip'
    $url = "https://www.nuget.org/api/v2/package/Microsoft.Web.WebView2/$Version"
    Write-Host "downloading $url"
    Invoke-WebRequest -Uri $url -OutFile $nupkg -UseBasicParsing

    $sha = [Security.Cryptography.SHA512]::Create()
    try { $got = [Convert]::ToBase64String($sha.ComputeHash([IO.File]::ReadAllBytes($nupkg))) }
    finally { $sha.Dispose() }
    if ($got -ne $Sha512) { throw "SHA-512 mismatch: expected $Sha512, got $got" }
    Write-Host "SHA-512 ok"

    $ex = Join-Path $tmp 'x'
    Expand-Archive -Path $nupkg -DestinationPath $ex

    New-Item -ItemType Directory -Force $win, $x64 | Out-Null
    $inc = Join-Path $ex 'build\native\include'
    Copy-Item -Force (Join-Path $inc 'WebView2.h') $win
    # EventToken.h ships in the Windows SDK; copy the package's own only if present.
    $tok = Join-Path $inc 'EventToken.h'
    if (Test-Path $tok) { Copy-Item -Force $tok $win }
    $lic = Get-ChildItem $ex -Filter 'LICENSE.txt' -Recurse | Select-Object -First 1
    if ($lic) { Copy-Item -Force $lic.FullName $win }
    $nat = Join-Path $ex 'build\native\x64'
    Copy-Item -Force (Join-Path $nat 'WebView2LoaderStatic.lib') $x64
    Copy-Item -Force (Join-Path $nat 'WebView2Loader.dll') $x64

    Set-Content -Encoding utf8 (Join-Path $win 'VERSION') $Version
    Write-Host "WebView2 SDK $Version -> $win"
}
finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
