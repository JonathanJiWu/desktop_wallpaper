<#
.SYNOPSIS
    Installs the latest release with the line in the README, the way a person would.

.DESCRIPTION
    Runs the line in Command Prompt and in PowerShell and then removes the program again, together
    with its settings. So run this on a machine that doesn't matter, such as a GitHub Actions runner.

.PARAMETER Readme
    The files with that line.
#>
param([Parameter(Mandatory)] [string[]] $Readme)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\desktop.ps1"
$programs = "$env:LOCALAPPDATA\Programs\WallpaperManager"

$lines = @(Get-Content $Readme | Where-Object { $_ -like 'cmd /c *' })
Check 'The same line is in every README' ($lines.Count -eq $Readme.Count -and @($lines | Sort-Object -Unique).Count -eq 1)

# Some people have a space in their user name, and so in the path of their temporary folder.
$env:TEMP = (New-Item "$env:TEMP\First Last" -ItemType Directory -Force).FullName
$files = foreach ($type in 'cmd', 'ps1') { "$env:TEMP\line.$type" }
$files | ForEach-Object { Set-Content $_ $lines[0] -Encoding Ascii }

foreach ($terminal in 'Command Prompt', 'PowerShell') {
    $said = if ($terminal -eq 'Command Prompt') {
        # The first time, the installer has a question, whether to start with Windows.
        'n' | & cmd /d /c $files[0]
    } else {
        # This time it is an update.
        & powershell -NoProfile -ExecutionPolicy Bypass -File $files[1]
    }
    $said | ForEach-Object { Note $_ }
    $window = Wait-Window WallpaperManagerWindow
    $version = if (Test-Path "$programs\wallpaper.exe") { & "$programs\wallpaper.exe" --version }
    Check "It installs the program in $terminal and opens it" ("$said" -like '*is installed.*' -and $version -and $window -ne 0) $version
    [Ui]::Close($window)
    Wait-Until { [Ui]::Window('WallpaperManagerWindow') -eq 0 } | Out-Null
}
$startup = & "$programs\wallpaper.exe" startup
Check 'The answer to the question counts, and an update keeps it' ("$startup" -like '*off*') "$startup"

& powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -DeleteWallpapers -Quiet | Out-Null
Check 'The program can be removed again' (-not (Test-Path $programs))

exit (Publish-Results 'README')
