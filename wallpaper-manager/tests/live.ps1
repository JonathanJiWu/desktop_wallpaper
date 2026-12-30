<#
.SYNOPSIS
    Tries out an unpacked copy with the real GitHub.

.PARAMETER Program
    Path of wallpaper.exe.

.PARAMETER Repository
    A repository with wallpapers. A private one needs WALLPAPER_GITHUB_TOKEN.

.PARAMETER Public
    A small public repository, which is read without a token, the way most people do it.

.PARAMETER Screenshot
    Where to save a picture of the window with the wallpapers of the first repository.
#>
param(
    [Parameter(Mandatory)] [string] $Program,
    [Parameter(Mandatory)] [string] $Repository,
    [string] $Public = 'https://github.com/tokyo-night/wallpapers',
    [string] $Screenshot
)

# A repository copied from another one, which GitHub finds only when it is asked to.
$fork = 'https://github.com/octocat/linguist'

# Not Stop: Windows PowerShell would end the script when a command prints an error.
$ErrorActionPreference = 'Continue'
$lines = New-Object System.Collections.Generic.List[string]
function Check([string] $What, $Ok) {
    $line = "$(if ($Ok) { 'PASS' } else { 'FAIL' })  $What"
    Write-Host $line
    $lines.Add($line)
}

function Note([string] $Text) { Write-Host $Text }
. "$PSScriptRoot\desktop.ps1"

function Test-Repository([string] $Link, [string] $Picture) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $answer = (& $Program add $Link 2>&1 | ForEach-Object { "$_" }) -join ' '
    if ($answer -like '*hourly limit*') {
        # Computers in a data center share addresses, and the quota that comes with them.
        $lines.Add("SKIP  $Link`: $answer")
        return
    }
    Check "Add $Link in $([int] $watch.Elapsed.TotalSeconds) s: $answer" ($LASTEXITCODE -eq 0)
    $images = & $Program list $Link --json | ConvertFrom-Json
    $broken = @($images | Where-Object { (Get-Item -LiteralPath $_.file).Length -ne $_.bytes })
    $size = [int] (($images | Measure-Object bytes -Sum).Sum / 1MB)
    Check "$(@($images | Where-Object bytes).Count) wallpapers, $size MB" ($size -gt 0 -and -not $broken)
    $answer = & $Program refresh $Link
    Check "Refresh: $answer" ("$answer" -like '*up to date*')
    $answer = & $Program next
    Check "$answer" ($LASTEXITCODE -eq 0)
    if ($Picture) {
        Clear-Desktop
        & $Program open
        $window = Wait-Window WallpaperManagerWindow
        Start-Sleep 8 # For the thumbnails.
        Save-Screen (Join-Path $PWD $Picture)
        [Ui]::Close($window)
        & $Program exit | Out-Null
    }
    & $Program remove $Link | Out-Null
}

Test-Repository $Repository $Screenshot
$token = $env:WALLPAPER_GITHUB_TOKEN
$env:WALLPAPER_GITHUB_TOKEN = ''
Test-Repository $Public
$env:WALLPAPER_GITHUB_TOKEN = $token

foreach ($words in '', 'gruvbox', $Public, $fork) {
    $found = & $Program search $words --json | ConvertFrom-Json
    $names = ($found | Select-Object -First 8).name -join ', '
    $expected = if ($words -like 'https:*') { $words -replace '^https://github.com/' } else { '*' }
    Check "Search '$words': $names" ($LASTEXITCODE -eq 0 -and $names -and $names -like $expected)
}
$answer = & $Program search 'octocat/there-is-no-such-repository' 2>&1 | ForEach-Object { "$_" }
Check "Search for a repository that doesn't exist: $answer" ($LASTEXITCODE -eq 0 -and "$answer" -like 'Nothing was found*')

if ($env:GITHUB_ACTIONS) { Write-Host "::notice title=Real GitHub::$($lines -join '%0A')" }
exit @($lines | Where-Object { $_ -like 'FAIL*' }).Count
