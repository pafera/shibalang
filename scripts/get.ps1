# Download and install the released shibac on Windows, without the installer window.
#
#   irm https://raw.githubusercontent.com/pafera/shibalang/main/scripts/get.ps1 | iex
#
# $env:SHIBA_VERSION picks a version other than the newest. It runs the same
# installer as the releases page offers, for this user only.
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072
    $repo = 'https://github.com/pafera/shibalang'
    $version = "$env:SHIBA_VERSION".TrimStart('v')
    if (-not $version) {
        $release = Invoke-RestMethod 'https://api.github.com/repos/pafera/shibalang/releases/latest'
        $version = $release.tag_name.TrimStart('v')
    }
    $name = "shibalang-$version-x86_64-pc-windows-msvc-setup.exe"
    $base = if ($env:SHIBA_BASE_URL) { $env:SHIBA_BASE_URL } else { "$repo/releases/download/v$version" }
    $work = Join-Path ([IO.Path]::GetTempPath()) "shiba-install-$PID"
    New-Item -ItemType Directory -Force $work | Out-Null
    try {
        $setup = Join-Path $work $name
        "Downloading $name"
        Invoke-WebRequest "$base/$name" -OutFile $setup -UseBasicParsing
        Invoke-WebRequest "$base/$name.sha256" -OutFile "$setup.sha256" -UseBasicParsing
        $want = ((Get-Content "$setup.sha256" -Raw).Trim() -split '\s+')[0]
        if ((Get-FileHash $setup -Algorithm SHA256).Hash -ne $want) { throw 'the download does not match its checksum' }
        $run = Start-Process $setup -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER' -Wait -PassThru
        if ($run.ExitCode -ne 0) { throw "the installer failed ($($run.ExitCode))" }
    } finally {
        Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
    }
    "Installed shibalang $version. Open a new terminal and run: shibac new hello"
    if (-not (Get-Command clang -ErrorAction SilentlyContinue) -and -not (Test-Path "$env:ProgramFiles\LLVM\bin\clang.exe")) {
        'shibac links with clang and the Visual Studio Build Tools. Install them with:'
        '  winget install LLVM.LLVM'
        '  winget install Microsoft.VisualStudio.2022.BuildTools --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"'
    }
}
