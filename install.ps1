# ==============================================================================
# The Sleepy Labs // Sleepy Mail Sorter - Installer (Windows)
# ==============================================================================
# Installs for the current user only (no admin needed):
#   %LOCALAPPDATA%\Programs\SleepyMailSorter\sleepy-mail-sorter.exe  (+ added to your PATH)
# Uses the matching release download (checksum checked) when there is one,
# otherwise builds from this folder with cargo.
#
#   powershell -ExecutionPolicy Bypass -File .\install.ps1 [-FromSource] [-Uninstall]
# ==============================================================================

param(
    [switch]$FromSource,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'
$Repo = 'TheSleepyLabs/sleepy-mail-sorter'
$Name = 'sleepy-mail-sorter'
$Dest = Join-Path $env:LOCALAPPDATA 'Programs\SleepyMailSorter'
$Exe = Join-Path $Dest "$Name.exe"

function Say($msg, $color = 'Gray') { Write-Host $msg -ForegroundColor $color }

# The user PATH is read and written raw through the registry so entries like
# %USERPROFILE%\bin stay unexpanded and the value keeps its REG_EXPAND_SZ type
# ([Environment]::SetEnvironmentVariable would save it as plain REG_SZ).
function Get-UserPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
    if (-not $key) { return '' }
    try {
        [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    } finally { $key.Close() }
}
function Set-UserPath($value) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        $key.SetValue('Path', [string]$value, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    } finally { $key.Close() }
    # Tell Explorer and new terminals that the environment changed (removing a variable
    # that doesn't exist sends that broadcast and changes nothing else).
    [Environment]::SetEnvironmentVariable('SleepyMailSorterRefresh', $null, 'User')
}

Say 'The Sleepy Labs // Sleepy Mail Sorter  installer' 'Magenta'
Say '------------------------------------------------------------------' 'DarkMagenta'

if ($Uninstall) {
    if (Test-Path $Exe) {
        & schtasks /Delete /TN 'Sleepy Mail Sorter' /F 2>$null | Out-Null
        Remove-Item -LiteralPath $Exe -Force
    }
    $parts = @((Get-UserPath) -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ne $Dest.TrimEnd('\')) })
    Set-UserPath ($parts -join ';')
    Say 'Sleepy Mail Sorter is uninstalled. Your email was not touched.' 'Green'
    Say "Settings are kept in $env:APPDATA\sleepy-mail-sorter (delete that folder to remove them)."
    exit 0
}

$Version = (Select-String -Path (Join-Path $PSScriptRoot 'Cargo.toml') -Pattern '^version = "(.+)"' |
    Select-Object -First 1).Matches[0].Groups[1].Value
$Target = 'x86_64-pc-windows-msvc'
$Work = Join-Path ([IO.Path]::GetTempPath()) ("sms-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Path $Work | Out-Null
$Built = $null

try {
    if (-not $FromSource) {
        $base = "https://github.com/$Repo/releases/download/v$Version"
        $file = "$Name-v$Version-$Target.zip"
        Say ">>> Looking for a ready-made download (v$Version, $Target)" 'Magenta'
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$base/$file" -OutFile (Join-Path $Work $file)
            Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile (Join-Path $Work 'SHA256SUMS')
            $want = (Get-Content (Join-Path $Work 'SHA256SUMS') | Where-Object { $_ -match [regex]::Escape($file) } |
                Select-Object -First 1) -split '\s+' | Select-Object -First 1
            $got = (Get-FileHash -Algorithm SHA256 (Join-Path $Work $file)).Hash.ToLower()
            if ($want -and ($want.ToLower() -eq $got)) {
                Expand-Archive -Path (Join-Path $Work $file) -DestinationPath $Work -Force
                $Built = Join-Path $Work "$Name.exe"
                Say '    Downloaded and checked.' 'Green'
            } else {
                Say "    The download doesn't match its published checksum, so I won't use it." 'Yellow'
            }
        } catch {
            Say "    None found; I'll build it on this computer instead." 'Gray'
        }
    }

    if (-not $Built) {
        if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            Say 'Rust (cargo) is needed to build Sleepy Mail Sorter and is not installed.' 'Yellow'
            Say 'Install it from https://rustup.rs (choose the default options), then run this again.'
            exit 1
        }
        Say '>>> Building (the first build takes a few minutes)' 'Magenta'
        Push-Location $PSScriptRoot
        try { & cargo build --release --locked; if ($LASTEXITCODE -ne 0) { throw 'The build failed (see above).' } }
        finally { Pop-Location }
        $Built = Join-Path $PSScriptRoot "target\release\$Name.exe"
    }

    Say ">>> Installing to $Dest" 'Magenta'
    New-Item -ItemType Directory -Path $Dest -Force | Out-Null
    Copy-Item -LiteralPath $Built -Destination $Exe -Force
    & $Exe --version

    $userPath = Get-UserPath
    $parts = @($userPath -split ';' | Where-Object { $_ })
    if (-not ($parts | Where-Object { $_.TrimEnd('\') -eq $Dest.TrimEnd('\') })) {
        Set-UserPath ((@($parts) + $Dest) -join ';')
        Say '    Added to your PATH (open a new terminal to use it).'
    }
}
finally {
    Remove-Item -LiteralPath $Work -Recurse -Force -ErrorAction SilentlyContinue
}

Say '------------------------------------------------------------------' 'DarkMagenta'
Say 'Installed.' 'Green'
Say 'Next: open a new terminal and run:'
Say '  sleepy-mail-sorter           the setup wizard (first time), then the status' 'Magenta'
Say '  sleepy-mail-sorter --help    every command' 'Magenta'
