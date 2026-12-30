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
function wallpaper { & "$programs\wallpaper.exe" @args }

$lines = @(Get-Content $Readme | Where-Object { $_ -like 'cmd /c *' })
Check 'The same line is in every README' ($lines.Count -eq $Readme.Count -and @($lines | Sort-Object -Unique).Count -eq 1)

# Some people have a space in their user name, and so in the path of their temporary folder.
$env:TEMP = (New-Item "$env:TEMP\First Last" -ItemType Directory -Force).FullName
foreach ($type in 'cmd', 'ps1') { Set-Content "$env:TEMP\line.$type" $lines[0] -Encoding Ascii }

function Test-Line([string] $Terminal, [scriptblock] $Run) {
    $said = & $Run
    $said | ForEach-Object { Note $_ }
    $window = Wait-Window WallpaperManagerWindow
    $version = if (Test-Path "$programs\wallpaper.exe") { wallpaper --version }
    Check "It installs the program in $Terminal and opens it" ("$said" -like '*is installed.*' -and $version -and $window -ne 0) $version
    [Ui]::Close($window)
    Wait-Until { [Ui]::Window('WallpaperManagerWindow') -eq 0 } | Out-Null
}

# The first time, the installer asks whether to start with Windows.
Test-Line 'Command Prompt' { 'n' | & cmd /d /c "$env:TEMP\line.cmd" }
$startup = wallpaper startup
Check 'It does what the answer says' ($startup -like '*off') $startup

# The second time, it is an update. That doesn't happen within seconds of the first start, when
# Windows is still busy with a program it has never seen before.
wallpaper interval 45m | Out-Null
Start-Sleep 20
Test-Line 'PowerShell' { & powershell -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\line.ps1" }
$kept = "$(wallpaper startup), $(wallpaper interval)"
Check 'An update keeps the settings' ($kept -like '*off, *45 minutes*') $kept

& powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -DeleteWallpapers -Quiet | Out-Null
Check 'The program can be removed again' (-not (Test-Path $programs))

exit (Publish-Results 'README')
