# Put a directory on the user's PATH, for PowerShell and cmd alike (both read
# HKCU\Environment), once. Used by install-windows.ps1 for ~\bin.
#
#   pwsh scripts/add-user-path.ps1 [dir]     # default ~\bin
#
# The value is read and written raw so `%USERPROFILE%`-style entries stay
# unexpanded and the value stays REG_EXPAND_SZ.
param([string]$Dir = (Join-Path $HOME 'bin'))
$ErrorActionPreference = 'Stop'

$full = [IO.Path]::GetFullPath($Dir).TrimEnd('\')
# Under the profile, stored as %USERPROFILE%\..., which survives a renamed profile.
$entry = if ($full.StartsWith($env:USERPROFILE + '\', [StringComparison]::OrdinalIgnoreCase)) {
    '%USERPROFILE%' + $full.Substring($env:USERPROFILE.Length)
} else {
    $full
}

$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
try {
    $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $parts = @($raw -split ';' | Where-Object { $_ -ne '' })
    $present = $parts | Where-Object {
        [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ieq $full
    }
    if ($present) {
        "$full is already on the user PATH"
    } else {
        $key.SetValue('Path', (($parts + $entry) -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
        "Added $entry to the user PATH; new PowerShell and cmd windows will see it"
    }
} finally {
    $key.Close()
}

# Tell running Explorer (and what it starts next) that the environment changed.
if (-not ('ShibaEnv' -as [type])) {
    Add-Type -Namespace '' -Name ShibaEnv -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam,
    string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@
}
$result = [UIntPtr]::Zero
[void][ShibaEnv]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)

# This session too.
if (-not (($env:Path -split ';') | Where-Object { $_.TrimEnd('\') -ieq $full })) {
    $env:Path = "$env:Path;$full"
}
