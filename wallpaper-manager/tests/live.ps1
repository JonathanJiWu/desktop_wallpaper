<#
.SYNOPSIS
    Tries out an unpacked copy with the real GitHub.

.PARAMETER Program
    Path of wallpaper.exe.

.PARAMETER Repository
    A repository with wallpapers, or a folder in it, such as owner/repository/folder. A private one needs
    WALLPAPER_GITHUB_TOKEN.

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
        # A single one, and what GitHub says to a key that may only read.
        $owner, $name, $folder = $Link -split '/', 3
        $path = ("$folder/$(@($images)[0].name)".Trim('/') -split '/' | ForEach-Object { [uri]::EscapeDataString($_) }) -join '/'
        $answer = & $Program pick "https://github.com/$owner/$name/blob/HEAD/$path" to pc
        $picked = & $Program list 'My wallpapers' --json | ConvertFrom-Json
        Check "Pick $path`: $answer" ($answer -like 'Added 1 wallpaper to My wallpapers.' -and $picked.bytes -eq @($images)[0].bytes)
        & $Program remove 'My wallpapers' | Out-Null
        $answer = ('' | & $Program repository $Link 2>&1 | ForEach-Object { "$_" }) -join ' '
        Check "Connect a repository with a key that may only read: $answer" ($LASTEXITCODE -eq 1 -and $answer -like "The key doesn't allow adding files to $Link*")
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
        # Until a picture is loaded, there is a certain gray in its place.
        $loaded = Wait-Until {
            $left, $top, $width, $height = [Ui]::Area($dialog, $ids.Previews)
            $list = Get-Screen (New-Object System.Drawing.Rectangle $left, $top, $width, $height)
            $dots = foreach ($x in 1..39) { foreach ($y in 1..19) { $list.GetPixel([int] ($width * $x / 40), [int] ($height * $y / 20)).ToArgb() } }
            $list.Dispose()
            @($dots -eq 0xFFE4E4E4).Count -lt 8
        } 60
        Check "Preview in $([int] $watch.Elapsed.TotalSeconds) s: $([Ui]::Text($dialog, $ids.Summary))" ($listed -and $loaded)
        $memory = {
            param($When)
            $process = Get-Process WallpaperManager | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
            Note ('Memory {0}: {1:n1} MB private, so far at most {2:n1} MB' -f $When, ($process.PrivateMemorySize64 / 1MB), ($process.PeakPagedMemorySize64 / 1MB))
        }
        & $memory 'with all these pictures'
        Wait-Until { [Ui]::Rows($dialog, $ids.Results) -gt 0 } 20 | Out-Null
        foreach ($name in 'Home', 'Space', 'Right', 'Right', 'Space', 'Down', 'Space') { [Ui]::Press($dialog, $ids.Previews, $keys[$name]) }
        $selected = Wait-Until { [Ui]::Text($dialog, $ids.Said) -like '3 selected, *' }
        # Out of the way, and with it the name of the picture that it points to.
        [System.Windows.Forms.Cursor]::Position = New-Object System.Drawing.Point 0, 0
        Start-Sleep 1
        Save-Screen (Join-Path $PWD ($Picture -replace '\.png$', '-preview.png'))
        [Ui]::Press($dialog, $ids.Previews, $keys.Enter)
        $gallery = Wait-Window WallpaperManagerGallery
        $shown = Wait-Until { [Ui]::Text($gallery, $ids.Caption) -like '* x *' } 30
        Start-Sleep 1
        Save-Screen (Join-Path $PWD ($Picture -replace '\.png$', '-gallery.png'))
        Check "In full size: $([Ui]::Text($gallery, $ids.Caption))" ($selected -and $shown)
        & $memory 'with one in full size'
        [Ui]::Close($gallery)
        Wait-Until { [Ui]::Window('WallpaperManagerGallery') -eq 0 } | Out-Null
        [Ui]::Close($dialog)
        Wait-Until { [Ui]::Window('WallpaperManagerAdd') -eq 0 } | Out-Null
        & $memory 'after browsing'
        [Ui]::Close($window)
        & $Program exit | Out-Null
    }
    & $Program remove $Link | Out-Null
}

# GitHub's machines have a small screen, unlike most people.
$answer = [Display]::Set([System.Windows.Forms.Screen]::PrimaryScreen.DeviceName, 1920, 1080, 0, 0)
Note "Screen $((Get-Monitors)[0].Bounds.Size), answer to a larger one: $answer"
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
