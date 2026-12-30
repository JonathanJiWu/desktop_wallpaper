<#
.SYNOPSIS
    Tries out an installed or unpacked copy with the real GitHub.

.PARAMETER Program
    Path of wallpaper.exe.

.PARAMETER Repository
    A repository with wallpapers. A private one needs WALLPAPER_GITHUB_TOKEN.
#>
param([Parameter(Mandatory)] [string] $Program, [Parameter(Mandatory)] [string] $Repository)

$ErrorActionPreference = 'Stop'
$lines = New-Object System.Collections.Generic.List[string]
function Say([string] $Line) { Write-Host $Line; $lines.Add($Line) }

$watch = [Diagnostics.Stopwatch]::StartNew()
$answer = & $Program add $Repository 2>&1
$added = $LASTEXITCODE -eq 0
Say "$(if ($added) { 'PASS' } else { 'FAIL' })  Add $Repository, $([int] $watch.Elapsed.TotalSeconds) s: $($answer -join ' ')"
$images = & $Program list $Repository --json | ConvertFrom-Json
$broken = @($images | Where-Object { (Get-Item -LiteralPath $_.file).Length -ne $_.bytes })
Say "$(if ($images -and -not $broken) { 'PASS' } else { 'FAIL' })  $(@($images).Count) wallpapers, $([int] (($images | Measure-Object bytes -Sum).Sum / 1MB)) MB"
$answer = & $Program refresh $Repository 2>&1
Say "$(if ("$answer" -like '*up to date*') { 'PASS' } else { 'FAIL' })  Refresh: $answer"
$answer = & $Program next 2>&1
Say "$(if ($LASTEXITCODE -eq 0) { 'PASS' } else { 'FAIL' })  Next: $answer"
$found = & $Program search --json | ConvertFrom-Json
Say "$(if (@($found).Count -ge 10) { 'PASS' } else { 'FAIL' })  Search finds $(@($found).Count) repositories: $(($found | Select-Object -First 5).name -join ', ')"
& $Program remove $Repository | Out-Null

if ($env:EXPLORE) {
    foreach ($words in '', 'nature', 'minimal', 'gruvbox') {
        Say "--- search '$words'"
        & $Program search $words --json | ConvertFrom-Json | Select-Object -First 25 | ForEach-Object { Say "$($_.stars) | $($_.megabytes) MB | $($_.name) | $($_.about)" }
    }
}
if ($env:GITHUB_ACTIONS) { Write-Host "::notice title=Real GitHub::$($lines -join '%0A')" }
exit @($lines | Where-Object { $_ -like 'FAIL*' }).Count
