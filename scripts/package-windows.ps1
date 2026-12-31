# Package shibac for Windows: a folder, its zip and the installer, in dist\.
# The counterpart of scripts/package.sh. Needs LLVM_SYS_231_PREFIX from
# scripts/setup-llvm-windows.ps1, and Inno Setup 6 for the installer.
#
#   pwsh scripts/package-windows.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$name = "shibalang-$version-x86_64-pc-windows-msvc"
$out = Join-Path $dist $name
Remove-Item -Recurse -Force $out, (Join-Path $dist 'registry') -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $out | Out-Null

$env:SHIBA_PREFIX = $out
& (Join-Path $PSScriptRoot 'install-windows.ps1') -NoPath
# It describes this machine's OpenSSL.
Remove-Item -Recurse -Force (Join-Path $out 'pkgconfig') -ErrorAction SilentlyContinue

foreach ($file in 'README.md', 'LICENSE', 'RUNTIME-EXCEPTION.md') {
    Copy-Item (Join-Path $root $file) $out
}
$licences = Join-Path $out 'THIRD-PARTY-LICENSES.txt'
python (Join-Path $PSScriptRoot 'third-party.py') $licences
if ($LASTEXITCODE -ne 0) { throw 'third-party.py failed' }
"`nTauri (the installers of shibac bundle)`n" | Add-Content $licences
Get-Content (Join-Path $root 'runtime\nsis\NOTICE') | Add-Content $licences
"`nLLVM`n" | Add-Content $licences
Get-Content (Join-Path $root 'packaging\LLVM-LICENSE.txt') | Add-Content $licences

# The first-party packages, as scripts/package.sh ships them.
$env:SHIBA_REGISTRY = "file://$dist\registry"
foreach ($package in Get-ChildItem (Join-Path $root 'packages') -Directory) {
    if (-not (Test-Path (Join-Path $package.FullName 'shiba.toml'))) { continue }
    Push-Location $package.FullName
    try {
        & (Join-Path $out 'shibac.exe') publish | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "could not publish $($package.Name)" }
    } finally { Pop-Location }
}
Remove-Item Env:SHIBA_REGISTRY
Copy-Item -Recurse (Join-Path $dist 'registry') (Join-Path $out 'registry')

function Write-Sum($path) {
    # LF alone: `sha256sum -c` takes a CR as part of the name.
    "$((Get-FileHash $path).Hash.ToLower())  $(Split-Path -Leaf $path)`n" | Set-Content -NoNewline -Encoding ascii "$path.sha256"
}
$zip = Join-Path $dist "$name.zip"
Compress-Archive -Force $out $zip
Write-Sum $zip

$iscc = (Get-Command iscc -ErrorAction SilentlyContinue).Source
if (-not $iscc) { $iscc = Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }
& $iscc /Qp "/DVersion=$version" "/DHome=$out" "/O$dist" "/F$name-setup" (Join-Path $root 'packaging\windows\shiba.iss')
if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
Write-Sum (Join-Path $dist "$name-setup.exe")
