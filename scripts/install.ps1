# Installs a released workctl binary for Windows into %USERPROFILE%\.workctl\bin.
#
#   $env:WORKCTL_VERSION = "0.2.1"       install this version and stay on it
#   $env:WORKCTL_HOME = "D:\tools\wc"    install into D:\tools\wc\bin
#   $env:WORKCTL_NO_MODIFY_PATH = "1"    leave the user PATH alone
#   $env:WORKCTL_RELEASE_URL = "..."     download from a mirror instead of GitHub
#
# Works in Windows PowerShell 5.1 and PowerShell 7, and when piped into Invoke-Expression.

function Install-Workctl {
    $ErrorActionPreference = 'Stop'
    $repository = 'mohamedrchalal/workctl'
    $wanted = "$env:WORKCTL_VERSION" -replace '^v', ''

    # The x86_64 binary also runs on Windows on Arm.
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'workctl installer: there is no 32-bit binary' }
    $ending = '-windows-x86_64.exe'

    # Runs a program without letting its messages stop the script. Returns whether it succeeded.
    function Test-Run([string]$Program, [string[]]$Arguments) {
        $ErrorActionPreference = 'Continue'
        & $Program @Arguments 2>$null | Out-Null
        $LASTEXITCODE -eq 0
    }

    function Get-Asset([string]$Asset, [string]$File, [string]$Version) {
        $place = if ($Version) { "download/v$Version" } else { 'latest/download' }
        $common = @('--fail', '--silent', '--location', '--proto-redir', '=https', '--output', $File)
        if ($env:WORKCTL_RELEASE_URL) {
            $url = $env:WORKCTL_RELEASE_URL.TrimEnd('/') + "/$place/$Asset"
            if (Test-Run 'curl.exe' ($common + @('--proto', '=https,file', $url))) { return }
            throw "workctl installer: could not download $url"
        }
        $url = "https://github.com/$repository/releases/$place/$Asset"
        if (Test-Run 'curl.exe' ($common + @('--proto', '=https', $url))) { return }
        # A private repository can only be read with a GitHub login.
        if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
            throw "workctl installer: could not download $Asset; if the repository is private, install the GitHub CLI and run 'gh auth login'"
        }
        $arguments = @('release', 'download')
        if ($Version) { $arguments += "v$Version" }
        $arguments += @('--repo', "github.com/$repository", '--pattern', $Asset, '--clobber', '--output', $File)
        if (-not (Test-Run 'gh' $arguments)) { throw "workctl installer: could not download $Asset" }
    }

    # The PATH of the user or of the system (machine), as it is stored. The tests run a copy of this
    # script that has other classes in place of the registry.
    function Get-StoredPath([string]$Owner) {
        $key = if ($Owner -eq 'user') {
            [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment')
        } else {
            [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Session Manager\Environment')
        }
        if (-not $key) { return '' }
        # Not expanded, so that entries such as %USERPROFILE%\bin stay as they are.
        try { [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames') }
        finally { $key.Close() }
    }

    function Set-StoredUserPath([string]$Value) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
        try {
            $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
            $key.SetValue('Path', $Value, $kind)
        }
        finally { $key.Close() }
        # Setting any variable this way tells running programs that the environment changed.
        [Environment]::SetEnvironmentVariable('WORKCTL_INSTALLER', $null, 'User')
    }

    # The registry belongs to the account, whatever USERPROFILE says. With another home directory,
    # as in a test, the installation is not the account's and must not end up in its PATH.
    function Test-OwnHome {
        "$env:USERPROFILE".TrimEnd('\') -eq [Environment]::GetFolderPath('UserProfile').TrimEnd('\')
    }

    function Get-Folder([string]$Entry) {
        [Environment]::ExpandEnvironmentVariables($Entry.Trim().Trim('"')).Replace('/', '\').TrimEnd('\')
    }

    # The first workctl in each folder of a PATH, in order.
    function Find-Copy([string]$Paths) {
        $endings = @("$env:PATHEXT" -split ';' | Where-Object { $_ }) + '.ps1'
        foreach ($entry in ($Paths -split ';')) {
            $folder = Get-Folder $entry
            if (-not $folder) { continue }
            foreach ($ending in $endings) {
                $file = "$folder\workctl$ending"
                if ([IO.File]::Exists($file)) { $file; break }
            }
        }
    }

    $home_ = if ($env:WORKCTL_HOME) { $env:WORKCTL_HOME } else { Join-Path $env:USERPROFILE '.workctl' }
    # A complete path, because it goes into PATH.
    $bin = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath((Join-Path $home_ 'bin'))
    $target = Join-Path $bin 'workctl.exe'
    function Confirm-TargetMissing {
        if (Test-Path -LiteralPath $target) {
            throw "workctl installer: $target exists already; use 'workctl update', or 'workctl update --to <VERSION>'"
        }
    }
    Confirm-TargetMissing
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    $attempt = [guid]::NewGuid().ToString('N')
    $new = Join-Path $bin "workctl-new-$attempt.exe"
    # The updater can clean up abandoned update-<digits>.sums files.
    $sums = Join-Path $bin "update-$PID$([DateTime]::UtcNow.Ticks).sums"
    $settings = Join-Path $bin 'update.json'
    # @spec WCTL-UPD-014
    # The updater locks the whole file. Its first byte also excludes another installer.
    $lock = $null
    try {
        $lock = [IO.File]::Open((Join-Path $bin 'update.lock'), 'OpenOrCreate', 'Write', 'ReadWrite')
        $lock.Lock(0, 1)
    }
    catch {
        if ($lock) { $lock.Dispose() }
        throw "workctl installer: cannot lock $bin\update.lock. Wait for any update or installation to finish and try again. $_"
    }
    try {
        Confirm-TargetMissing
        if (Test-Path -LiteralPath $settings) {
            # Reinstalling is also how a user replaces damaged settings.
            $text = [IO.File]::ReadAllText($settings)
            try { $saved = ConvertFrom-Json -InputObject $text -ErrorAction Stop }
            catch { $saved = $null }
            if ($saved -and $saved.PSObject.Properties['change'] -and $saved.change) {
                foreach ($copy in 'workctl-previous.exe', 'workctl-older.exe') {
                    if (Test-Path -LiteralPath (Join-Path $bin $copy) -PathType Leaf) {
                        throw "workctl installer: an update was interrupted. Run .\$copy update --check in $bin to repair it."
                    }
                }
                throw "workctl installer: no copy remains to repair the interrupted update. To reinstall, move update.json out of $bin and try again. Keep it as a record of the previous pin."
            }
        }
        Get-Asset 'SHA256SUMS' $sums $wanted
        $pattern = '^([0-9a-f]{64}) [ *](workctl-(\d+\.\d+\.\d+)' + [regex]::Escape($ending) + ')$'
        $entries = @(Get-Content -LiteralPath $sums | Where-Object { $_ -cmatch $pattern })
        if ($entries.Count -ne 1) { throw 'workctl installer: the release has no single binary for Windows' }
        $null = $entries[0] -cmatch $pattern
        $expected, $asset, $version = $Matches[1], $Matches[2], $Matches[3]
        if ($wanted -and $version -ne $wanted) {
            throw "workctl installer: the release v$wanted contains version $version"
        }
        # By version, so that both files come from the same release even if a newer one appears now.
        Get-Asset $asset $new $version

        $found = (Get-FileHash -LiteralPath $new -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($found -ne $expected) {
            throw "workctl installer: $asset does not match its checksum: expected $expected, found $found"
        }
        $named = & $new --version
        if ($LASTEXITCODE -ne 0 -or $named -ne "workctl $version") {
            throw "workctl installer: the downloaded binary does not start as version $version"
        }

        # This file tells workctl that it may update the copy beside it. No byte order mark.
        Confirm-TargetMissing
        $pin = if ($wanted) { "`"$version`"" } else { 'null' }
        [IO.File]::WriteAllText($settings, "{`"auto`": false, `"pin`": $pin, `"checked_at`": 0}`n")
        Move-Item -LiteralPath $new -Destination $target
    }
    finally {
        try { Remove-Item -LiteralPath $new, $sums -Force -ErrorAction SilentlyContinue }
        finally { $lock.Dispose() }
    }
    Write-Output "Installed workctl $version in $bin"

    if (-not $env:WORKCTL_NO_MODIFY_PATH -and (Test-OwnHome)) {
        $path = Get-StoredPath 'user'
        $entries = @($path -split ';')
        # First, so that a copy from Cargo or another tool does not run in its place.
        if ((Get-Folder $entries[0]) -ne $bin) {
            $rest = @($entries | Where-Object { (Get-Folder $_) -ne $bin })
            $verb = if ($rest.Count -lt $entries.Count) { 'Moved' } else { 'Added' }
            Set-StoredUserPath $(if ($path) { (@($bin) + $rest) -join ';' } else { $bin })
            Write-Output "$verb $bin to the front of your user PATH."
        }
        # For the rest of this session, if the script runs in it.
        if (@(Find-Copy $env:Path)[0] -ne $target) { $env:Path = "$bin;$env:Path" }
    }

    # A new terminal gets the system's PATH first and then the user's.
    $stored = (Get-StoredPath 'machine') + ';' + (Get-StoredPath 'user')
    $named = @($target)
    foreach ($copy in (Find-Copy "$stored;$env:Path")) {
        if ($named -contains $copy) { continue }
        $named += $copy
        Write-Output "Another workctl is on your PATH: $copy"
    }
    $first = @(Find-Copy $stored)[0]
    if (-not $first) {
        Write-Output "Add $bin to your PATH to use it."
    } elseif ($first -eq $target) {
        Write-Output "A new terminal will run $first"
    } else {
        Write-Output "A new terminal will run $first, not the copy that was just installed. Remove that one, or put $bin before its folder on your PATH. The system's PATH comes before yours."
    }
}

Install-Workctl
