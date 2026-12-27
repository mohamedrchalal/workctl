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

    $home_ = if ($env:WORKCTL_HOME) { $env:WORKCTL_HOME } else { Join-Path $env:USERPROFILE '.workctl' }
    $bin = Join-Path $home_ 'bin'
    $target = Join-Path $bin 'workctl.exe'
    if (Test-Path -LiteralPath $target) {
        throw "workctl installer: $target exists already; use 'workctl update', or 'workctl update --to <VERSION>'"
    }
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    $new = Join-Path $bin 'workctl-new.exe'
    $sums = Join-Path $bin 'update.sums'
    try {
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
        $pin = if ($wanted) { "`"$version`"" } else { 'null' }
        [IO.File]::WriteAllText((Join-Path $bin 'update.json'), "{`"auto`": false, `"pin`": $pin, `"checked_at`": 0}`n")
        Move-Item -LiteralPath $new -Destination $target
    }
    finally {
        Remove-Item -LiteralPath $new, $sums -Force -ErrorAction SilentlyContinue
    }
    Write-Output "Installed workctl $version in $bin"

    if (($env:Path -split ';') -contains $bin) { return }
    if ($env:WORKCTL_NO_MODIFY_PATH) {
        Write-Output "Add $bin to your PATH to use it."
        return
    }
    # Read and written through the registry, so that entries such as %USERPROFILE%\bin stay as they are.
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        if (($path -split ';') -notcontains $bin) {
            $joined = (@($path.TrimEnd(';'), $bin) | Where-Object { $_ }) -join ';'
            $key.SetValue('Path', $joined, 'ExpandString')
            # Setting any variable this way tells running programs that the environment changed.
            [Environment]::SetEnvironmentVariable('WORKCTL_INSTALLER', $null, 'User')
        }
    }
    finally { $key.Close() }
    $env:Path = "$env:Path;$bin"
    Write-Output "Added $bin to your user PATH. It works here now, and in terminals you open from now on."
}

Install-Workctl
