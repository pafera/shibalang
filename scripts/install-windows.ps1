# Rebuild shibac (release) and reinstall it with its runtime and std into ~/bin.
# The Windows counterpart of scripts/install-macos.sh and scripts/install.sh
# (docs/windows.md): LLVM lookup, staged install, user PATH, version check.
#
#   pwsh scripts/install-windows.ps1              # LLVM 23.1 required: first
#                                                 # scripts/setup-llvm-windows.ps1
#   pwsh scripts/install-windows.ps1 -Cranelift   # without LLVM (--release then
#                                                 # needs backend = "cranelift")
#   $env:SHIBA_PREFIX = 'D:\tools'; pwsh scripts/install-windows.ps1
#
# Layout: $SHIBA_PREFIX\{shibac.exe, libshiba_rt.a, std\}, default ~\bin.
[CmdletBinding()]
param(
    [switch]$Cranelift,
    # Leave the user PATH alone.
    [switch]$NoPath
)
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$prefix = if ($env:SHIBA_PREFIX) { $env:SHIBA_PREFIX } else { Join-Path $HOME 'bin' }

if (-not $IsWindows -and $PSVersionTable.PSEdition -eq 'Core') {
    throw 'not Windows; use scripts/install-macos.sh or scripts/install-linux.sh'
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'no cargo on PATH (install rustup: https://rustup.rs)'
}
# The runtime is compiled by clang for x86_64-pc-windows-msvc (docs/windows.md).
if (-not (Get-Command clang -ErrorAction SilentlyContinue)) {
    $llvmBin = Join-Path $env:ProgramFiles 'LLVM\bin'
    if (Test-Path (Join-Path $llvmBin 'clang.exe')) {
        $env:Path = "$llvmBin;$env:Path"
    } else {
        throw 'no clang on PATH: winget install LLVM.LLVM, or put the LLVM release archive''s bin on PATH (docs/windows.md)'
    }
}

# LLVM 23.1 with llvm-config and static libraries (the LLVM release archive,
# not the winget installer, which has neither) enables the release backend.
$features = @()
$llvmConfig = if ($env:LLVM_SYS_231_PREFIX) {
    Join-Path $env:LLVM_SYS_231_PREFIX 'bin\llvm-config.exe'
} else {
    (Get-Command llvm-config -ErrorAction SilentlyContinue).Source
}
if ($llvmConfig -and (Test-Path $llvmConfig)) {
    $features = @('--features', 'llvm')
    # LLVM's archive is built with the static CRT and rpmalloc, which replaces
    # its malloc: shibac must link the static CRT too (docs/windows.md). Programs
    # shibac builds still use the UCRT DLL.
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
} elseif ($Cranelift) {
    $features = @('--no-default-features')
} else {
    throw 'no LLVM 23.1 found: run scripts/setup-llvm-windows.ps1 and set LLVM_SYS_231_PREFIX, or rerun with -Cranelift'
}

Push-Location $root
try {
    $messages = & cargo build --release -p shibac @features --message-format=json
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
$outDir = $messages |
    Where-Object { $_ -match '"reason":"build-script-executed"' -and $_ -match 'shiba_link' } |
    ForEach-Object { ($_ | ConvertFrom-Json).out_dir } |
    Select-Object -Last 1
if (-not $outDir -or -not (Test-Path (Join-Path $outDir 'libshiba_rt.a'))) {
    $outDir = Get-ChildItem (Join-Path $root 'target\release\build\shiba_link-*\out\libshiba_rt.a') -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime | Select-Object -Last 1 | ForEach-Object { $_.DirectoryName }
}
if (-not $outDir) { throw 'libshiba_rt.a was not built' }

New-Item -ItemType Directory -Force $prefix | Out-Null
$stage = Join-Path $prefix ".shibac-install.$PID"
New-Item -ItemType Directory -Force $stage | Out-Null
try {
    Copy-Item (Join-Path $root 'target\release\shibac.exe') $stage
    Copy-Item (Join-Path $outDir 'libshiba_rt.a') $stage
    Copy-Item -Recurse (Join-Path $root 'std') (Join-Path $stage 'std')
    Remove-Item -Recurse -Force (Join-Path $stage 'std\target') -ErrorAction SilentlyContinue
    Copy-Item (Join-Path $root 'LICENSE'), (Join-Path $root 'RUNTIME-EXCEPTION.md') (Join-Path $stage 'std')

    # A running shibac.exe cannot be overwritten or deleted, but it can be
    # renamed: move the old one aside, then the new one in.
    foreach ($name in 'shibac.exe', 'libshiba_rt.a') {
        $target = Join-Path $prefix $name
        if (Test-Path $target) {
            $aside = "$target.old.$PID"
            Move-Item -Force $target $aside
            Remove-Item -Force $aside -ErrorAction SilentlyContinue
        }
        Move-Item (Join-Path $stage $name) $target
    }
    $std = Join-Path $prefix 'std'
    if (Test-Path $std) {
        $aside = "$std.old.$PID"
        Move-Item $std $aside
        Remove-Item -Recurse -Force $aside -ErrorAction SilentlyContinue
    }
    Move-Item (Join-Path $stage 'std') $std
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
# `pkg-config` has no system directory of `.pc` files on Windows; shibac also
# searches `pkgconfig\` beside itself. OpenSSL for Windows
# (winget install ShiningLight.OpenSSL.Dev) ships none, so write its: the
# static libraries, so a program needs no OpenSSL DLL beside it.
$openssl = Join-Path $env:ProgramFiles 'OpenSSL-Win64'
if (Test-Path (Join-Path $openssl 'lib\VC\x64\MD\libssl_static.lib')) {
    $pc = Join-Path $prefix 'pkgconfig'
    New-Item -ItemType Directory -Force $pc | Out-Null
    $dir = $openssl -replace '\\', '/' -replace ' ', '\ '
    @(
        # Not `prefix`: pkgconf on Windows replaces that with a path relative
        # to the .pc file.
        "root=$dir",
        'Name: OpenSSL',
        'Description: OpenSSL for Windows (Shining Light), static',
        "Version: $((Get-Item (Join-Path $openssl 'bin\openssl.exe')).VersionInfo.ProductVersion)",
        'Cflags: -I${root}/include',
        'Libs: -L${root}/lib/VC/x64/MD -llibssl_static -llibcrypto_static -lcrypt32 -luser32 -ladvapi32 -lws2_32'
    ) | Set-Content -Encoding ascii (Join-Path $pc 'openssl.pc')
}

# Leftovers a running shibac.exe kept from an earlier install.
Get-ChildItem $prefix -Filter '*.old.*' -ErrorAction SilentlyContinue |
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

if (-not $NoPath) {
    & (Join-Path $PSScriptRoot 'add-user-path.ps1') $prefix
}

$shibac = Join-Path $prefix 'shibac.exe'
$want = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$got = & $shibac --version
# `shibac <version> (<commit> <date>)`, or without the bracket from a source zip.
if ($got -ne "shibac $want" -and $got -notlike "shibac $want (*") {
    throw "--version says '$got', Cargo.toml says $want"
}
"Installed $shibac ($got)"
