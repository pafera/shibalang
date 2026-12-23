# Make the LLVM 23.1 release archive usable by llvm-sys (shibac's `llvm`
# feature, the release backend) on x86_64-pc-windows-msvc. docs/windows.md.
#
#   pwsh scripts/setup-llvm-windows.ps1 -Llvm C:\llvm\clang+llvm-23.1.7-x86_64-pc-windows-msvc
#   $env:LLVM_SYS_231_PREFIX = '<the -Prefix it prints>'
#   pwsh scripts/install-windows.ps1
#
# The archive (clang+llvm-23.1.7-x86_64-pc-windows-msvc.tar.xz from the LLVM
# release page) has llvm-config and the static libraries, but:
#  - `llvm-config --system-libs` names zlib (zs.lib), zstd (an absolute
#    S:/... path) and libxml2 (xml2s.lib), none of which it ships: zlib and
#    zstd are built here from the libz-sys and zstd-sys crate sources, with
#    the static CRT as LLVM is; libxml2 only serves llvm-mt, so an empty
#    library stands in;
#  - shibac links LLVM with the static CRT (rpmalloc replaces its malloc), so
#    rustc looks up the Windows SDK import libraries itself: they are copied
#    beside LLVM's;
#  - the absolute zstd path is not a name rustc's `-l` takes: a wrapper
#    `llvm-config` (scripts/windows/llvm-config-wrap.c) in -Prefix rewrites it.
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$Llvm,
    # Where the wrapper goes: LLVM_SYS_231_PREFIX names this directory.
    [string]$Prefix = (Join-Path (Split-Path -Parent $Llvm) 'llvm-sys-prefix')
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$real = Join-Path $Llvm 'bin\llvm-config.exe'
if (-not (Test-Path $real)) { throw "no ${real}: extract the LLVM release archive there" }
$lib = Join-Path $Llvm 'lib'
$clang = (Get-Command clang -ErrorAction SilentlyContinue).Source
if (-not $clang) { $clang = Join-Path $env:ProgramFiles 'LLVM\bin\clang.exe' }
$llvmLib = Join-Path (Split-Path -Parent $clang) 'llvm-lib.exe'
if (-not (Test-Path $clang)) { throw 'no clang: winget install LLVM.LLVM, or put the LLVM release archive''s bin on PATH (docs/windows.md)' }

# The C sources, from the cargo registry (fetched by a throwaway package).
function Find-Crate($name) {
    Get-ChildItem (Join-Path $HOME '.cargo\registry\src') -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Get-ChildItem $_.FullName -Directory -Filter "$name-*" } |
        Sort-Object Name | Select-Object -Last 1
}
if (-not (Find-Crate 'libz-sys') -or -not (Find-Crate 'zstd-sys')) {
    $fetch = Join-Path ([IO.Path]::GetTempPath()) "shiba-llvm-fetch-$PID"
    New-Item -ItemType Directory -Force (Join-Path $fetch 'src') | Out-Null
    Set-Content (Join-Path $fetch 'src\main.rs') 'fn main() {}'
    @(
        '[package]', 'name = "fetch"', 'version = "0.1.0"', 'edition = "2021"',
        '[dependencies]', 'libz-sys = { version = "1", features = ["static"] }',
        'zstd-sys = "2"'
    ) | Set-Content (Join-Path $fetch 'Cargo.toml')
    Push-Location $fetch
    try { cargo fetch; if ($LASTEXITCODE -ne 0) { throw 'cargo fetch failed' } }
    finally { Pop-Location; Remove-Item -Recurse -Force $fetch -ErrorAction SilentlyContinue }
}
$zlib = Join-Path (Find-Crate 'libz-sys').FullName 'src\zlib'
$zstd = Join-Path (Find-Crate 'zstd-sys').FullName 'zstd\lib'

$work = Join-Path ([IO.Path]::GetTempPath()) "shiba-llvm-libs-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
try {
    $cflags = @('--target=x86_64-pc-windows-msvc', '-O2', '-fms-runtime-lib=static', '-D_CRT_SECURE_NO_WARNINGS')
    function Build-Lib($name, $sources, $extra) {
        $objs = @()
        foreach ($source in $sources) {
            $obj = Join-Path $work ("$name-" + [IO.Path]::GetFileNameWithoutExtension($source) + '.obj')
            & $clang @cflags @extra -c $source -o $obj
            if ($LASTEXITCODE -ne 0) { throw "clang failed on ${source}" }
            $objs += $obj
        }
        & $llvmLib "-out:$(Join-Path $lib "$name.lib")" @objs
        if ($LASTEXITCODE -ne 0) { throw "llvm-lib failed for ${name}" }
    }
    $zfiles = 'adler32', 'compress', 'crc32', 'deflate', 'infback', 'inffast', 'inflate',
        'inftrees', 'trees', 'uncompr', 'zutil', 'gzclose', 'gzlib', 'gzread', 'gzwrite' |
        ForEach-Object { Join-Path $zlib "$_.c" }
    Build-Lib 'zs' $zfiles @()
    $zsfiles = Get-ChildItem (Join-Path $zstd 'common\*.c'), (Join-Path $zstd 'compress\*.c'),
        (Join-Path $zstd 'decompress\*.c') | ForEach-Object FullName
    Build-Lib 'zstd_static' $zsfiles @('-DZSTD_DISABLE_ASM', "-I$zstd", "-I$(Join-Path $zstd 'common')")
    $empty = Join-Path $work 'empty.c'
    Set-Content $empty 'static int shiba_unused_xml2;'
    Build-Lib 'xml2s' @($empty) @()
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# The SDK import libraries llvm-config names.
$kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
$sdk = Get-ChildItem $kits -Directory | Where-Object { Test-Path (Join-Path $_.FullName 'um\x64\psapi.lib') } |
    Sort-Object { [version]$_.Name } | Select-Object -Last 1
if (-not $sdk) { throw "no Windows SDK under $kits (VS Build Tools, Windows SDK)" }
foreach ($name in 'psapi', 'shell32', 'ole32', 'uuid', 'advapi32', 'ws2_32', 'ntdll') {
    Copy-Item (Join-Path $sdk.FullName "um\x64\$name.lib") (Join-Path $lib "$name.lib") -Force
}

# The wrapper.
New-Item -ItemType Directory -Force (Join-Path $Prefix 'bin') | Out-Null
$realC = ($real -replace '\\', '/')
& $clang --target=x86_64-pc-windows-msvc -O2 -D_CRT_SECURE_NO_WARNINGS "-DREAL=`"$realC`"" `
    (Join-Path $root 'scripts\windows\llvm-config-wrap.c') -o (Join-Path $Prefix 'bin\llvm-config.exe')
if ($LASTEXITCODE -ne 0) { throw 'could not build the llvm-config wrapper' }
$version = & (Join-Path $Prefix 'bin\llvm-config.exe') --version
"LLVM $version ready. Set LLVM_SYS_231_PREFIX=$Prefix (then scripts/install-windows.ps1)."
