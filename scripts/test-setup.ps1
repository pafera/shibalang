# Install dist\*-setup.exe silently, build a program with it, and uninstall it.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$setup = Get-ChildItem (Join-Path $root 'dist\*-setup.exe') | Select-Object -First 1
$app = Join-Path $env:LOCALAPPDATA 'Programs\shibalang'
function UserPath { [string](Get-Item HKCU:\Environment).GetValue('Path', '', 'DoNotExpandEnvironmentNames') }
$before = UserPath
foreach ($round in 1, 2) {
    $run = Start-Process $setup.FullName -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER' -Wait -PassThru
    if ($run.ExitCode -ne 0) { throw "setup exited with $($run.ExitCode)" }
}
$entries = @((UserPath) -split ';' | Where-Object { $_ -eq $app })
if ($entries.Count -ne 1) { throw "PATH holds the folder $($entries.Count) times" }

$work = Join-Path ([IO.Path]::GetTempPath()) "shiba-setup-$PID"
New-Item -ItemType Directory $work | Out-Null
Push-Location $work
try {
    $shibac = Join-Path $app 'shibac.exe'
    & $shibac new hello
    Set-Location hello
    foreach ($mode in @(), @('--release')) {
        $said = & $shibac run @mode
        if ($LASTEXITCODE -ne 0 -or "$said" -notmatch 'hello, world') { throw "run $mode said '$said'" }
    }
    & $shibac add regex
    & $shibac check
    if ($LASTEXITCODE -ne 0) { throw 'a package from the shipped registry does not check' }
} finally {
    Pop-Location
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

$run = Start-Process (Join-Path $app 'unins000.exe') -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait -PassThru
Start-Sleep 3
if (Test-Path (Join-Path $app 'shibac.exe')) { throw 'the uninstaller left shibac.exe' }
if ((UserPath) -ne $before.TrimEnd(';')) { throw "PATH was '$before' and is now '$(UserPath)'" }
'test-setup: ok'
