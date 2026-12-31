<#
.SYNOPSIS
    Installs, updates or removes Wallpaper Manager for the current user. Needs no administrator rights.

.DESCRIPTION
    Copies the two programs to %LOCALAPPDATA%\Programs\WallpaperManager, makes the "wallpaper"
    command available in PowerShell and Windows Terminal, and adds a Start menu shortcut and an
    entry in Settings > Apps > Installed apps.

.PARAMETER Startup
    On or Off: whether the slideshow starts when you sign in to Windows. If left out, it asks the
    first time, and an update keeps what was chosen.

.PARAMETER Uninstall
    Removes the program again.

.PARAMETER DeleteWallpapers
    Together with -Uninstall: also deletes settings and downloaded wallpapers. Asks if left out.

.PARAMETER Quiet
    Asks nothing and opens no window. Startup stays off unless -Startup On is given.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File install.ps1 -Startup On
#>
[CmdletBinding()]
param(
    [ValidateSet('On', 'Off')] [string] $Startup,
    [switch] $Uninstall,
    [switch] $DeleteWallpapers,
    [switch] $Quiet
)

$ErrorActionPreference = 'Stop'
$programs = 'WallpaperManager.exe', 'wallpaper.exe'
$target = Join-Path $env:LOCALAPPDATA 'Programs\WallpaperManager'
$data = Join-Path $env:LOCALAPPDATA 'WallpaperManager'
$command = Join-Path $target 'wallpaper.exe'
$window = Join-Path $target 'WallpaperManager.exe'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Wallpaper Manager.lnk'
$appEntry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\WallpaperManager'

function Confirm-Choice([string] $Question, [bool] $Default) {
    if ($Quiet) { return $Default }
    $answer = Read-Host "$Question $(if ($Default) { '[Y/n]' } else { '[y/N]' })"
    if ($answer) { $answer -match '^\s*y' } else { $Default }
}

# A program that is running can be neither replaced nor deleted, and this one may be downloading.
function Wait-ForCommand {
    while (Get-Process wallpaper -ErrorAction Ignore | Where-Object Path -eq $command) {
        $problem = 'The wallpaper command is still busy in a terminal window. Let it finish, then'
        if ($Quiet) { throw "$problem try again." }
        Read-Host "$problem press Enter" | Out-Null
    }
}

function Stop-Running {
    if (Test-Path $command) { & $command exit | Out-Null }
    # The window, if it is open. Only ours: another copy may be running from elsewhere.
    Get-Process WallpaperManager -ErrorAction Ignore | Where-Object Path -eq $window | ForEach-Object {
        $_.CloseMainWindow() | Out-Null
        if (-not $_.WaitForExit(3000)) { $_ | Stop-Process -Force }
    }
}

# Windows holds on to the file of a program for a moment after it has ended. Until then, it can be
# neither replaced nor deleted. If it takes longer, the attempt will tell what is wrong.
function Wait-ForFiles {
    foreach ($file in $command, $window) {
        for ($attempt = 0; $attempt -lt 100 -and (Test-Path $file); $attempt++) {
            try { [IO.File]::Open($file, 'Open', 'ReadWrite', 'None').Close(); break }
            catch [IO.IOException] { Start-Sleep -Milliseconds 100 }
            catch { break }
        }
    }
}

# Adds the program's folder to the user's Path, or takes it out, and leaves everything else in it
# exactly as it is, including references such as %USERPROFILE%.
function Update-Path([bool] $Add) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    $before = [string] $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $folders = @($before -split ';' | Where-Object { $_ -and $_.TrimEnd('\') -ne $target })
    if ($Add) { $folders += $target }
    $after = $folders -join ';'
    if ($after -ne $before) {
        $key.SetValue('Path', $after, 'ExpandString')
        # Setting any variable this way tells running programs that the environment has changed.
        [Environment]::SetEnvironmentVariable('WallpaperManagerInstalling', '1', 'User')
        [Environment]::SetEnvironmentVariable('WallpaperManagerInstalling', [NullString]::Value, 'User')
    }
    $key.Dispose()
    $env:Path = (@($env:Path -split ';' | Where-Object { $_ -and $_.TrimEnd('\') -ne $target }) + @(if ($Add) { $target })) -join ';'
}

function Install-WallpaperManager {
    # Next to this script in a downloaded package, or freshly built from the source code.
    $source = $PSScriptRoot, (Join-Path $PSScriptRoot 'target\release') |
        Where-Object { Test-Path (Join-Path $_ $programs[0]) } | Select-Object -First 1
    if (-not $source) {
        throw "WallpaperManager.exe isn't next to this script. Unpack the whole download first, or build it with: cargo build --release"
    }

    $isUpdate = Test-Path $appEntry
    Wait-ForCommand
    Stop-Running
    Wait-ForFiles
    New-Item $target -ItemType Directory -Force | Out-Null
    # Someone may run the installed copy of this script, and files can't be copied onto themselves.
    if ($source -ne $target) {
        foreach ($file in $programs) {
            Copy-Item (Join-Path $source $file) $target -Force
            # Windows would otherwise warn about a download each time the program starts.
            Unblock-File (Join-Path $target $file)
        }
        Copy-Item $PSCommandPath (Join-Path $target 'install.ps1') -Force
    }
    Update-Path -Add $true

    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut)
    $link.TargetPath = $window
    $link.Description = 'Wallpapers from public GitHub repositories'
    $link.Save()

    $version = (Get-Item $window).VersionInfo.ProductVersion
    $size = [int] ((Get-ChildItem $target | Measure-Object Length -Sum).Sum / 1KB)
    $remove = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $target 'install.ps1')`" -Uninstall"
    New-Item $appEntry -Force | Out-Null
    @{
        DisplayName = 'Wallpaper Manager'; DisplayVersion = $version; DisplayIcon = $window
        InstallLocation = $target; UninstallString = $remove; QuietUninstallString = "$remove -Quiet"
    }.GetEnumerator() | ForEach-Object { New-ItemProperty $appEntry $_.Key -Value $_.Value | Out-Null }
    @{ NoModify = 1; NoRepair = 1; EstimatedSize = $size }.GetEnumerator() |
        ForEach-Object { New-ItemProperty $appEntry $_.Key -Value $_.Value -PropertyType DWord | Out-Null }

    if (-not $Startup -and -not $isUpdate -and -not $Quiet) {
        $Startup = if (Confirm-Choice 'Start the slideshow whenever you sign in to Windows?' $true) { 'On' } else { 'Off' }
    }
    if ($Startup) { & $command startup $Startup.ToLower() | Out-Null }

    Write-Host "Wallpaper Manager $version is installed. You find it in the Start menu."
    Write-Host 'In a new PowerShell or Terminal window you can also type: wallpaper help'
    if ($Quiet) { Start-Process $window '--tray' } else { Start-Process $window }
}

function Uninstall-WallpaperManager {
    if (-not $DeleteWallpapers -and (Test-Path $data)) {
        $script:DeleteWallpapers = Confirm-Choice 'Also delete your settings and the downloaded wallpapers?' $false
    }
    Wait-ForCommand
    Stop-Running
    $chosen, $collections = $data, @()
    if (Test-Path $command) {
        $chosen = (& $command status --json | ConvertFrom-Json).folder
        $collections = & $command list --json | ConvertFrom-Json
        & $command startup off | Out-Null
        # That also takes the key for the user's repository out of Windows' Credential Manager.
        & $command repository none | Out-Null
        if ($DeleteWallpapers) {
            # The program knows which files it has downloaded and leaves all others alone.
            foreach ($collection in $collections) { & $command remove $collection.name }
            Get-ChildItem $data -File -Force -ErrorAction Ignore | Remove-Item -Force
            foreach ($folder in (Join-Path $data 'Wallpapers'), $data) {
                if ((Test-Path $folder) -and -not (Get-ChildItem $folder -Force)) { Remove-Item $folder -Force }
            }
        }
    }
    Update-Path -Add $false
    Wait-ForFiles
    foreach ($item in $shortcut, $appEntry, $target) {
        if (Test-Path $item) { Remove-Item $item -Recurse -Force }
    }
    Write-Host 'Wallpaper Manager has been removed.'
    $places = @($data | Where-Object { Test-Path $_ })
    # A folder that the user has chosen may hold other things too, which are none of our business.
    if ("$chosen" -notlike "$data\*" -and ($collections | Where-Object { Test-Path $_.folder })) { $places += $chosen }
    foreach ($place in $places) { Write-Host "Your settings or wallpapers are still in $place" }
}

if ($Uninstall) { Uninstall-WallpaperManager } else { Install-WallpaperManager }
