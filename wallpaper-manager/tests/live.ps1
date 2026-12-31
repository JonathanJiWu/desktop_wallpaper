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
    Where to save a picture of the window with the wallpapers of the first repository. Next to it,
    there will be one of the preview.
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
. "$PSScriptRoot\desktop.ps1"

function Test-Repository([string] $Link, [string] $Picture) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $answer = (& $Program add $Link 2>&1 | ForEach-Object { "$_" }) -join ' '
    if ($answer -like '*limit for requests*') {
        # Computers in a data center share addresses, and the quota that comes with them.
        Note "SKIP  $Link`: $answer"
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
        [Ui]::Click($window, $ids.Add)
        $dialog = Wait-Window WallpaperManagerAdd
        [Ui]::Type($dialog, $ids.Link, $Link)
        $watch.Restart()
        $listed = Wait-Until { [Ui]::Rows($dialog, $ids.Previews) -gt 0 } 20
        # The middles of the first six pictures. Until they are loaded, there is a certain gray.
        $loaded = Wait-Until {
            $area = [Ui]::Area($dialog, $ids.Previews)
            $list = Get-Screen (New-Object System.Drawing.Rectangle $area[0], $area[1], $area[2], $area[3])
            $missing = foreach ($x in 90, 274, 458) { foreach ($y in 50, 157) { if ($list.GetPixel($x, $y).ToArgb() -eq 0xFFE4E4E4) { $x } } }
            $list.Dispose()
            -not $missing
        } 60
        Check "Preview in $([int] $watch.Elapsed.TotalSeconds) s: $([Ui]::Text($dialog, $ids.Summary))" ($listed -and $loaded)
        Save-Screen (Join-Path $PWD ($Picture -replace '\.png$', '-preview.png'))
        $process = Get-Process WallpaperManager | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
        Note ('Memory of the window after the preview: {0:n1} MB private, at most {1:n1} MB' -f ($process.PrivateMemorySize64 / 1MB), ($process.PeakPagedMemorySize64 / 1MB))
        [Ui]::Close($dialog)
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

exit (Publish-Results 'Real GitHub')
