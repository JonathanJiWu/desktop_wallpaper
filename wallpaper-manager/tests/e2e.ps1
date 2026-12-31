<#
.SYNOPSIS
    Tests a package from start to finish on a real Windows desktop.

.DESCRIPTION
    Installs the package, downloads wallpapers from a stand-in for GitHub, looks at what is really
    on the desktop, uses the window and the command line, measures CPU and memory, and
    uninstalls. It changes the wallpaper and the user's settings, so run it on a machine that
    doesn't matter, such as a GitHub Actions runner.

.PARAMETER Package
    Folder with the two programs, install.cmd and install.ps1.

.PARAMETER Output
    Folder for the results and screenshots.

.PARAMETER HalfHour
    Also waits for a real change after 30 minutes.
#>
param([Parameter(Mandatory)] [string] $Package, [Parameter(Mandatory)] [string] $Output, [switch] $HalfHour)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\desktop.ps1"
$Output = (New-Item $Output -ItemType Directory -Force).FullName
$programs = "$env:LOCALAPPDATA\Programs\WallpaperManager"
$data = "$env:LOCALAPPDATA\WallpaperManager"

# --- Helpers ---

# Runs a command that may fail and returns everything it says. Windows PowerShell would otherwise
# end the script at the first line of an error message.
function Try-Wallpaper {
    $ErrorActionPreference = 'Continue'
    ($input | & wallpaper @args 2>&1 | ForEach-Object { "$_" }) -join ' '
}

function Status { wallpaper status --json | ConvertFrom-Json }
function Current { Split-Path (Status).current -Leaf }
function Tray { Get-Process WallpaperManager -ErrorAction Ignore | Where-Object { $_.MainWindowHandle -eq 0 } | Select-Object -First 1 }

# What Windows says about the background. Type 0 is a picture, 2 its own slideshow and 3 Spotlight.
function Get-Background {
    $type = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers' -ErrorAction Ignore).BackgroundType
    $spotlight = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\DesktopSpotlight\Settings' -ErrorAction Ignore).EnabledState
    "type '$type', Spotlight '$spotlight', $([Desktop]::Wallpaper)"
}

# Opens the menu of the icon next to the clock with the mouse and presses a key in it.
function Use-Menu([byte] $Key) {
    foreach ($try in 1..3) {
        $place = [Ui]::IconPlace([Ui]::Window('WallpaperManagerTray'))
        [Ui]::Mouse($place[0], $place[1], $true)
        $opened = Wait-Until { [Ui]::Visible() | Where-Object { [Ui]::Name($_) -like '#32768 *' } } 5
        Start-Sleep -Milliseconds 500
        Save-Screen "$Output\menu-$([char] $Key)$try.png"
        $front = [Ui]::InFront
        if ($front -like 'WallpaperManagerTray *') { break }
        # GitHub's machine with Windows 11 opens a terminal with wsl now and then. A window that
        # comes to the front closes any menu.
        Note "The menu was interrupted by $front"
        Get-Process wsl -ErrorAction Ignore | Stop-Process -Force
        Start-Sleep 1
    }
    Press-Keys $Key
    $opened
}

# The interface of the desktop itself, to see what it says and to start its own slideshow.
Add-Type @'
using System;
using System.Runtime.InteropServices;

[ComImport, Guid("B92B56A9-8B55-4E14-9A89-0199BBB6F93B"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IDesktopWallpaper {
    void SetWallpaper([MarshalAs(UnmanagedType.LPWStr)] string monitor, [MarshalAs(UnmanagedType.LPWStr)] string file);
    [return: MarshalAs(UnmanagedType.LPWStr)] string GetWallpaper([MarshalAs(UnmanagedType.LPWStr)] string monitor);
    [return: MarshalAs(UnmanagedType.LPWStr)] string GetMonitorDevicePathAt(uint index);
    uint GetMonitorDevicePathCount();
    void GetMonitorRECT(IntPtr monitor, IntPtr rect);
    void SetBackgroundColor(uint color);
    uint GetBackgroundColor();
    void SetPosition(int position);
    int GetPosition();
    void SetSlideshow(IntPtr items);
    IntPtr GetSlideshow();
    void SetSlideshowOptions(int options, uint milliseconds);
    void GetSlideshowOptions(out int options, out uint milliseconds);
    void AdvanceSlideshow(IntPtr monitor, int direction);
    int GetStatus();
}

public static class Desktop {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode, PreserveSig = false)]
    static extern void SHCreateItemFromParsingName(string path, IntPtr context, ref Guid type, out IntPtr item);
    [DllImport("shell32.dll", PreserveSig = false)]
    static extern void SHCreateShellItemArrayFromShellItem(IntPtr item, ref Guid type, out IntPtr items);

    static IDesktopWallpaper Get() {
        return (IDesktopWallpaper) Activator.CreateInstance(Type.GetTypeFromCLSID(new Guid("C2CF3110-460E-4FC1-B9D0-8A1C0C9CC4BD")));
    }
    public static string Wallpaper { get { return Get().GetWallpaper(null); } }
    public static int Position { get { return Get().GetPosition(); } }
    public static bool HasSlideshow { get { return (Get().GetStatus() & 2) != 0; } }
    public static void StartSlideshow(string folder) {
        Guid itemType = new Guid("43826D1E-E718-42EE-BC55-A1E261C37BFE"), arrayType = new Guid("B63EA76D-1F85-456F-A19C-48159EFA858B");
        IntPtr item, items;
        SHCreateItemFromParsingName(folder, IntPtr.Zero, ref itemType, out item);
        SHCreateShellItemArrayFromShellItem(item, ref arrayType, out items);
        Get().SetSlideshow(items);
    }
}
'@

# --- Preparations ---

$pictures = @{
    'red.png' = 'Red'; 'green.jpg' = 'Green'; 'blue.bmp' = 'Blue'
    'orange.png' = 'Orange'; 'purple.jpg' = 'Purple'; 'small.png' = 'Magenta'; 'yellow.png' = 'Yellow'
}
$repositories = Join-Path $Output 'github'
foreach ($name in 'red.png', 'green.jpg', 'blue.bmp') { New-Picture "$repositories\octo\colors\$name" $pictures[$name] }
'Not an image' | Set-Content "$repositories\octo\colors\README.md"
New-Picture "$repositories\octo\nested\a\b\orange.png" Orange
New-Picture "$repositories\octo\nested\a\purple.jpg" Purple
New-Picture "$repositories\octo\nested\small.png" Magenta 200 150
New-Picture "$repositories\octo\nested\.github\banner.png" White
$webp = 'UklGRnQKAABXRUJQVlA4IGgKAAAwNgGdASpABoQDPpFIoU0lpCMiIAgAsBIJaW7hd2Ee3AAAE9gHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZMQAA/v+rtv//na2GIHsf//3T1/3T1/3T1/J3imwIAA9B+wIABmQIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='
# As long as a picture can be, and a single pixel high.
New-Picture "$repositories\octo\strip\strip.png" Red 60000 1
New-Item "$repositories\octo\webp" -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllBytes("$repositories\octo\webp\cyan.webp", [Convert]::FromBase64String($webp))

$env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8099'
$server = Start-Process python -ArgumentList "`"$PSScriptRoot\mock_github.py`" `"$repositories`" 8099" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Output\requests.txt"

try {
    $system = Get-CimInstance Win32_OperatingSystem
    Note "$($system.Caption) $($system.Version), $env:PROCESSOR_ARCHITECTURE, PowerShell $($PSVersionTable.PSVersion)"
    Note "Screen $([System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Size), Explorer running: $([bool] (Get-Process explorer -ErrorAction Ignore))"

    Complete-Welcome
    Note "Background of a new user: $(Get-Background)"
    Save-Screen "$Output\new.png"

    # 1. Install and launch
    $null | & "$Package\install.cmd" -Quiet -Startup On # Without input, it can't wait for a key if it fails.
    Check '1. The installer succeeds without administrator rights' ($LASTEXITCODE -eq 0)
    $env:Path = "$([Environment]::GetEnvironmentVariable('Path', 'Machine'));$([Environment]::GetEnvironmentVariable('Path', 'User'))"
    Check '1. The wallpaper command is on the Path' ((Get-Command wallpaper -ErrorAction Ignore).Source -eq "$programs\wallpaper.exe")
    Check '1. There is a Start menu shortcut' (Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Wallpaper Manager.lnk")
    $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').WallpaperManager
    Check '1. It starts with Windows' ($run -eq "`"$programs\WallpaperManager.exe`" --tray") $run
    Check '1. The tray process is running' (Wait-Until { (Status).running })
    Check '1. Its icon is next to the clock' (Wait-Until { [Ui]::IconPlace([Ui]::Window('WallpaperManagerTray')) })
    $size = (Get-ChildItem $programs | Measure-Object Length -Sum).Sum / 1MB
    Check '1. The program is small' ($size -lt 3) ('{0:n1} MB on disk' -f $size)

    Clear-Desktop
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Start-Process "$programs\WallpaperManager.exe"
    $window = Wait-Window WallpaperManagerWindow
    Check '1. The window opens' ($window -ne 0) "$($watch.ElapsedMilliseconds) ms, including the time to notice"

    Start-Sleep 1
    Save-Screen "$Output\empty.png"

    # 2. and 3. Add repositories, one with each interface
    $answer = wallpaper add https://github.com/octo/colors
    Check '2. A repository is added with the command line' ($LASTEXITCODE -eq 0) ($answer -join ' ')
    [Ui]::Click($window, $ids.Add)
    $dialog = Wait-Window WallpaperManagerAdd
    Check '2. The dialog lists public repositories' (Wait-Until { [Ui]::Rows($dialog, $ids.Results) -eq 4 }) "$([Ui]::Rows($dialog, $ids.Results)) found"
    [Ui]::Type($dialog, $ids.Link, 'only words')
    [Ui]::Press($dialog, $ids.Link, $keys.Enter)
    Check '2. Enter searches for words' (Wait-Until { Select-String 'q=only%20words' "$Output\requests.txt" -Quiet })

    # What a repository has, before it is added
    $asked = { param($What) @(Select-String $What "$Output\requests.txt" -SimpleMatch).Count }
    [Ui]::Press($dialog, $ids.Results, $keys.End)
    $shown = Wait-Until { [Ui]::Text($dialog, $ids.Summary) -like 'octo/colors: 3 wallpapers, *' }
    Check 'Preview: selecting a repository shows what it has' ($shown -and [Ui]::Text($dialog, $ids.Link) -eq 'octo/colors') "$([Ui]::Text($dialog, $ids.Summary)) ($([Ui]::Text($dialog, $ids.About)))"
    [Ui]::Type($dialog, $ids.Link, 'octo/strip')
    $shown = Wait-Until { [Ui]::Text($dialog, $ids.Summary) -like 'octo/strip: 1 wallpaper*' -and (& $asked '/raw/octo/strip/') -eq 1 }
    Start-Sleep 2
    Check 'Preview: even an extremely long picture does no harm' ($shown -and [Ui]::Responds($dialog)) "$([Ui]::Text($dialog, $ids.Summary))"
    [Ui]::Type($dialog, $ids.Link, 'octo/missing')
    $explained = Wait-Until { [Ui]::Text($dialog, $ids.About) -like "octo/missing wasn't found*" }
    Check 'Preview: a repository that does not exist is explained' ($explained -and [Ui]::Rows($dialog, $ids.Previews) -eq 0) "$([Ui]::Text($dialog, $ids.Summary)): $([Ui]::Text($dialog, $ids.About))"
    [Ui]::Type($dialog, $ids.Link, 'https://github.com/octo/nested/tree/main')
    $colors = 'Orange', 'Purple', 'Magenta'
    $shown = Wait-Until { [Ui]::Rows($dialog, $ids.Previews) -eq 3 -and @(Find-Colors $dialog $ids.Previews $colors).Count -eq 3 }
    Check 'Preview: a link shows the wallpapers themselves' $shown "$([Ui]::Text($dialog, $ids.Summary)): $(Find-Colors $dialog $ids.Previews $colors)"
    Save-Screen "$Output\browse.png"
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen
    $before = [Ui]::Area($dialog)
    $share = $before[2] * $before[3] / ($screen.WorkingArea.Width * $screen.WorkingArea.Height)
    Check 'Browse: the window takes most of the screen' ($share -gt 0.75) "$before"
    Enter-Window $dialog
    Press-Keys $keys.F11
    $covers = "$([Ui]::Area($dialog))" -eq "0 0 $($screen.Bounds.Width) $($screen.Bounds.Height)" -and
        [Ui]::Name([Ui]::At($screen.Bounds.Width / 2, $screen.Bounds.Height - 4)) -like 'WallpaperManagerAdd *'
    $shown = Wait-Until { @(Find-Colors $dialog $ids.Previews $colors).Count -eq 3 }
    Save-Screen "$Output\browse-full-screen.png"
    Press-Keys $keys.Escape
    $after = [Ui]::Area($dialog)
    Check 'Browse: F11 makes it cover the screen, Escape ends that' ($covers -and $shown -and "$after" -eq "$before") "$after"
    [Ui]::Maximize($dialog)
    Start-Sleep 1
    $maximized = [Ui]::Area($dialog)
    foreach ($time in 1..2) { Press-Keys $keys.F11 }
    $again = [Ui]::Area($dialog)
    [Ui]::Restore($dialog)
    Start-Sleep 1
    $after = [Ui]::Area($dialog)
    Check 'Browse: F11 twice leaves a maximized window as it was' ("$again" -eq "$maximized" -and "$maximized" -ne "$before" -and "$after" -eq "$before") "$maximized, $again, $after"
    Wait-Until { @(Find-Colors $dialog $ids.Previews $colors).Count -eq 3 } | Out-Null
    $spot = Find-Color $dialog $ids.Previews Orange
    [Ui]::DoubleClick($spot.X, $spot.Y)
    $gallery = Wait-Window WallpaperManagerGallery
    $large = Wait-Until { (Find-Color $gallery 0 Orange).Share -gt 0.6 }
    $caption = [Ui]::Text($gallery, $ids.Caption)
    Save-Screen "$Output\gallery.png"
    Check 'Gallery: a double-click shows a picture across the screen' ($large -and $caption -like 'a/b/orange.png  |  1600 x 900  |  * of 3') $caption
    # Neither a caption nor a button that can't be used is a part of the picture.
    foreach ($name in 'Caption', 'Onwards') {
        Press-Keys $keys.End
        $left, $top, $width, $height = [Ui]::Area($gallery, $ids[$name])
        [Ui]::Mouse($left + $width / 2, $top + $height / 2, $false)
        Start-Sleep -Milliseconds 700
    }
    Check 'Gallery: clicks beside the picture leave it alone' ([Ui]::Text($gallery, $ids.Zoom) -eq '&Actual size') "$([Ui]::Text($gallery, $ids.Caption)), $([Ui]::Text($gallery, $ids.Zoom))"
    while ([Ui]::Text($gallery, $ids.Caption) -notlike 'a/b/orange.png*' -and $places++ -lt 3) { Press-Keys $keys.Up }
    [Ui]::Click($gallery, $ids.Zoom)
    # The picture is 1600 pixels wide.
    $expected = if ($screen.Bounds.Width -lt 1600) { 0.9 } else { 0.6 }
    $zoomed = Wait-Until { (Find-Color $gallery 0 Orange).Share -gt $expected }
    Press-Keys $keys.Escape
    $closed = Wait-Until { [Ui]::Window('WallpaperManagerGallery') -eq 0 }
    Check 'Gallery: it can show the actual size, and Escape closes it' ($zoomed -and $closed -and [Ui]::InFront -like 'WallpaperManagerAdd *') "in front: $([Ui]::InFront)"
    Check 'Gallery: opening it selects nothing' ([Ui]::Text($dialog, $ids.Said) -like 'Click pictures to select them*') "$([Ui]::Text($dialog, $ids.Said))"
    $loaded = & $asked '/raw/octo/nested/'
    $saved = (Test-Path "$data\Wallpapers\octo__nested") -or (wallpaper list --json | ConvertFrom-Json).Count -ne 1
    Check 'Preview: each of them is loaded once, and nothing is saved' ($loaded -eq 3 -and -not $saved) "$loaded loaded, saved: $saved"
    $spoken = foreach ($name in 'Link', 'Results', 'Previews') { "$name '$([Ui]::SpokenName($dialog, $ids[$name]))'" }
    Check 'Preview: the lists have names for screen readers' (-not ($spoken -like "* ''")) ($spoken -join ', ')
    [Ui]::Click($dialog, $ids.Ok)
    Check '2. A repository is added with the window' (Wait-Until { (wallpaper list --json | ConvertFrom-Json).Count -eq 2 })
    Check '2. GitHub is not asked again for what the preview knew' ((& $asked '/octo/nested/git/trees/main') -eq 1) "$(& $asked '/octo/nested/git/trees/main') times"
    Check '3. All images are downloaded' (Wait-Until { (Status).wallpapers -eq 6 }) "$((Status).wallpapers) wallpapers"
    $files = Get-ChildItem "$data\Wallpapers" -Recurse -File | Where-Object Name -notlike '.*' | ForEach-Object Name | Sort-Object
    Check '3. Only images are downloaded' (($files -join ' ') -eq 'blue.bmp green.jpg orange.png purple.jpg red.png small.png') ($files -join ' ')

    # 4. The right collection
    $lists = foreach ($name in 'octo/colors', 'octo/nested') { (wallpaper list $name --json | ConvertFrom-Json).name -join ' ' }
    Check '4. Each collection has its own wallpapers' (($lists -join ' | ') -eq 'blue.bmp green.jpg red.png | a/b/orange.png a/purple.jpg small.png') ($lists -join ' | ')
    $shown = Wait-Until { [Ui]::Rows($window, $ids.Collections) -eq 2 -and [Ui]::Rows($window, $ids.Wallpapers) -eq 3 }
    Check '4. The window shows them' $shown "$([Ui]::Text($window, $ids.WallpapersHeading))"
    Start-Sleep 2
    Save-Screen "$Output\window.png"

    # 5. Fill, and the other modes
    Clear-Desktop
    Save-Screen "$Output\cleared.png"
    $desktop = 'HKCU:\Control Panel\Desktop'
    foreach ($name in 'red.png', 'green.jpg', 'blue.bmp') {
        wallpaper set $name | Out-Null
        Check "5. $name appears on the desktop" (Test-Desktop $pictures[$name]) "expected $($pictures[$name]), saw $seen"
    }
    Note "Background now: $(Get-Background)"
    $registry = Get-ItemProperty $desktop
    Check '5. Fill is the default' ($registry.WallpaperStyle -eq '10' -and $registry.TileWallpaper -eq '0') "WallpaperStyle $($registry.WallpaperStyle)"
    wallpaper set small.png | Out-Null
    Check '5. Fill covers the whole screen' ((Test-Desktop Magenta 0.5 0.5) -and (Test-Desktop Magenta 0.98 0.05)) $seen
    Check '5. The desktop itself confirms it' ([Desktop]::Wallpaper -eq (Status).current_file -and [Desktop]::Position -eq 4) "$([Desktop]::Wallpaper), position $([Desktop]::Position)"
    $positions = @{ Center = 0; Tile = 1; Stretch = 2; Fit = 3; Fill = 4; Span = 5 }
    $styles = [ordered] @{ Fit = '6 0'; Stretch = '2 0'; Center = '0 0'; Tile = '0 1'; Span = '22 0'; Fill = '10 0' }
    foreach ($mode in $styles.Keys) {
        wallpaper mode $mode | Out-Null
        # The desktop writes this down with some delay.
        $applied = Wait-Until { $r = Get-ItemProperty $desktop; "$($r.WallpaperStyle) $($r.TileWallpaper)" -eq $styles[$mode] }
        Check "5. Display mode $mode" ($applied -and [Desktop]::Position -eq $positions[$mode]) "position $([Desktop]::Position), WallpaperStyle and TileWallpaper $($styles[$mode]): $applied"
        if ($mode -eq 'Center') {
            # Windows fades from one wallpaper to the next.
            $small = (Test-Desktop Magenta 0.98 0.05 -Not) -and (Test-Desktop Magenta 0.5 0.5)
            Check '5. Center leaves a small image small' $small "corner $((Get-Screen).GetPixel(1000, 40))"
            wallpaper next | Out-Null
            Check '5. The next wallpaper keeps the display mode' ([Desktop]::Position -eq 0)
            wallpaper set small.png | Out-Null
        }
    }
    $webpAnswer = Try-Wallpaper add octo/webp
    $webpAnswer += Try-Wallpaper set cyan.webp
    $works = Test-Desktop Cyan 0.5 0.5 5
    Note "WebP wallpapers work on this version of Windows: $works (saw $seen; $webpAnswer)"
    wallpaper remove octo/webp | Out-Null

    # What else can be going on with the desktop
    wallpaper set red.png | Out-Null
    Press-Keys 0x5B, 0x11, 0x44 # Windows+Ctrl+D: a new virtual desktop
    wallpaper set green.jpg | Out-Null
    $new = Test-Desktop Green
    Press-Keys 0x5B, 0x11, 0x25 # Windows+Ctrl+Left: back to the first one
    $first = Test-Desktop Green 0.5 0.5 4
    Note "Virtual desktops: the new one follows: $new. The first one follows: $first (saw $seen)"
    Press-Keys 0x5B, 0x11, 0x27
    Press-Keys 0x5B, 0x11, 0x73 # Windows+Ctrl+F4: close it
    [Desktop]::StartSlideshow("$repositories\octo\colors")
    $started = Wait-Until { [Desktop]::HasSlideshow }
    wallpaper set blue.bmp | Out-Null
    $works = Test-Desktop Blue
    $stopped = Wait-Until { -not [Desktop]::HasSlideshow } 5
    if ([Environment]::OSVersion.Version.Build -ge 26200) {
        Check 'The slideshow of Windows gives way' ($started -and $works -and $stopped)
    } else {
        Note "The slideshow of Windows gives way: $stopped. It is known not to before Windows 11 25H2"
    }

    wallpaper set red.png | Out-Null
    $damaged = "$data\Wallpapers\octo__colors\damaged.jpg"
    [IO.File]::WriteAllBytes($damaged, [IO.File]::ReadAllBytes("$repositories\octo\colors\green.jpg")[0..300])
    $answer = Try-Wallpaper set damaged.jpg
    $code = $LASTEXITCODE
    Test-Desktop Red 0.5 0.5 2 | Out-Null
    Note "A damaged image: exit code $code, `"$answer`", the desktop shows $seen"
    Remove-Item $damaged

    # 6. Every 30 minutes. Pretend that the last change was almost 30 minutes ago.
    Check '6. The interval is 30 minutes at first' ((Status).interval_minutes -eq 30)
    Check '6. The slideshow is on at first' (Status).slideshow
    wallpaper next | Out-Null
    $status = Status
    Check '6. The next change is due 30 minutes after the last' ($status.next_change - $status.last_change -eq 1800)
    wallpaper exit | Out-Null
    $before = Current
    $state = Get-Content "$data\state.json" -Raw
    $almost = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - 1800 + 12
    $state -replace '"changed": \d+', "`"changed`": $almost" | Set-Content "$data\state.json" -Encoding Ascii
    Start-Process "$programs\WallpaperManager.exe" '--tray'
    Start-Sleep 6
    $early = (Current) -eq $before
    $changed = Wait-Until -Seconds 15 { (Current) -ne $before }
    $late = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $almost - 1800
    Check '6. The wallpaper changes by itself after 30 minutes, not before' ($early -and $changed) "$before to $(Current), $late s after it was due"

    # 7. Rotation across collections
    wallpaper interval 1m | Out-Null
    $changes = (Status).last_change
    $tray = Tray
    $cpu = $tray.TotalProcessorTime.TotalMilliseconds
    Check '7. A new interval is used at once' (Wait-Until -Seconds 75 { (Status).last_change -ne $changes }) 'after 1 minute'
    Start-Sleep 2
    $tray.Refresh()
    $used = $tray.TotalProcessorTime.TotalMilliseconds - $cpu
    $private = $tray.PrivateMemorySize64 / 1MB
    Check '10. A change of wallpaper takes little CPU time' ($used -lt 500) ('{0:n0} ms' -f $used)
    Check '10. Memory stays small after changing the wallpaper' ($private -lt 20) ('{0:n1} MB private, {1:n1} MB working set' -f $private, ($tray.WorkingSet64 / 1MB))
    wallpaper interval 30m | Out-Null
    $shown = foreach ($number in 1..12) { wallpaper next | Out-Null; (Status).current }
    $repeats = @(1..11 | Where-Object { $shown[$_] -eq $shown[$_ - 1] }).Count
    $different = @($shown | Sort-Object -Unique)
    Check '7. Every wallpaper of both collections gets its turn' ($different.Count -eq 6) "$($different.Count) of 6"
    Check '7. No wallpaper is shown twice in a row' ($repeats -eq 0)
    wallpaper disable octo/nested | Out-Null
    $shown = foreach ($number in 1..8) { wallpaper next | Out-Null; (Status).current }
    Check '7. A disabled collection is left out' (-not ($shown -like 'octo__nested*'))
    wallpaper enable octo/nested | Out-Null

    # 8. After a restart
    wallpaper interval 45m | Out-Null
    wallpaper mode Stretch | Out-Null
    wallpaper set red.png | Out-Null
    $before = Status
    Get-Process WallpaperManager | Stop-Process -Force
    Check '8. Without its tray icon the slideshow counts as not running' (-not (Status).running)
    # What Windows does when the user signs in.
    $command = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').WallpaperManager
    Start-Process cmd "/c $command" -WindowStyle Hidden
    Check '8. It is back after signing in' (Wait-Until { (Status).running })
    $after = Status
    $same = foreach ($name in 'interval_minutes', 'mode', 'current', 'last_change', 'next_change', 'wallpapers', 'collections', 'slideshow') {
        if ($before.$name -ne $after.$name) { "$name $($before.$name) became $($after.$name)" }
    }
    Check '8. Settings, wallpapers and the slideshow survive a restart' (-not $same) ($same -join ', ')
    wallpaper stop | Out-Null
    wallpaper exit | Out-Null
    Start-Process "$programs\WallpaperManager.exe" '--tray'
    Start-Sleep 1
    Check '8. A paused slideshow stays paused' (-not (Status).slideshow)
    wallpaper start | Out-Null
    wallpaper interval 30m | Out-Null
    wallpaper mode Fill | Out-Null

    # The computer was asleep when a change was due. The tray only notices when it is told.
    foreach ($number in 1..3) {
        wallpaper exit | Out-Null
        wallpaper next | Out-Null
        wallpaper start | Out-Null
        Start-Sleep 2 # Until it has taken its first look.
        $state = Get-Content "$data\state.json" -Raw
        $state -replace '"changed": \d+', '"changed": 1000' | Set-Content "$data\state.json" -Encoding Ascii
        $window = [Ui]::Window('WallpaperManagerTray')
        [Ui]::WakeUp($window)
        $changed = Wait-Until { [long] ((Get-Content "$data\state.json" -Raw | ConvertFrom-Json).changed) -gt 1000 }
        $responds = [Ui]::Responds($window)
        Check "Waking up: the overdue change is made and the tray goes on" ($changed -and $responds) "changed: $changed, responds: $responds"
        # Everything else would wait for a tray that hangs.
        if (-not $responds) { Tray | Stop-Process -Force }
    }

    # On most of GitHub's computers, this is another drive.
    wallpaper folder "$Output\moved" | Out-Null
    $status = Status
    wallpaper next | Out-Null
    $moved = $LASTEXITCODE -eq 0 -and $status.folder -eq "$Output\moved" -and $status.wallpapers -eq 6 -and -not (Test-Path "$data\Wallpapers\octo__colors")
    Check 'The wallpapers can be moved' $moved "$($status.wallpapers) wallpapers, from $(Split-Path $data -Qualifier) to $(Split-Path $status.folder -Qualifier)"
    wallpaper folder "$data\Wallpapers" | Out-Null
    Check 'And back again' ((Status).wallpapers -eq 6 -and -not (Get-ChildItem "$Output\moved" -Force))

    # Without a connection
    $env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:9'
    $problem = Try-Wallpaper refresh octo/colors
    Check 'Offline: a refresh fails with an explanation' ($LASTEXITCODE -eq 1 -and $problem -like '*internet connection*') $problem
    wallpaper next | Out-Null
    Check 'Offline: the slideshow goes on' ($LASTEXITCODE -eq 0)
    $env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8099'

    # 9. PowerShell and Terminal
    foreach ($shell in 'powershell', 'pwsh') {
        if (-not (Get-Command $shell -ErrorAction Ignore)) { Note "$shell isn't installed here"; continue }
        $answer = & $shell -NoProfile -Command {
            $names = (wallpaper list --json | ConvertFrom-Json).name -join ','
            wallpaper interval 10m | Out-Null
            $minutes = (wallpaper status --json | ConvertFrom-Json).interval_minutes
            wallpaper nonsense 2>$null
            "$names $minutes $LASTEXITCODE $((wallpaper list | Measure-Object -Line).Lines)"
        }
        Check "9. Commands work in $shell" ("$answer" -eq 'octo/colors,octo/nested 10 2 3') "$answer"
    }
    $answer = cmd /c "wallpaper previous && wallpaper next && echo done"
    Check '9. Commands can be chained in cmd' ($answer[-1] -match 'done') ($answer -join ' ')
    Remove-Item "$repositories\octo\colors\red.png"
    New-Picture "$repositories\octo\colors\yellow.png" Yellow
    $answer = wallpaper refresh octo/colors
    Check '9. A refresh brings the collection up to date' ("$answer" -like '*Downloaded 1 wallpaper. Removed 1 wallpaper.*') "$answer"
    wallpaper interval 30m | Out-Null

    # The window, driven the way a person would
    Start-Process "$programs\WallpaperManager.exe"
    $window = Wait-Window WallpaperManagerWindow
    Start-Sleep 1
    $before = Current
    [Ui]::Click($window, $ids.Next)
    Check 'Window: Next changes the wallpaper' (Wait-Until { (Current) -ne $before }) "$([Ui]::Text($window, $ids.Status))"
    [Ui]::Click($window, $ids.Toggle)
    Check 'Window: Pause stops the slideshow' (Wait-Until { -not (Status).slideshow })
    [Ui]::Click($window, $ids.Toggle)
    Check 'Window: Resume continues it' (Wait-Until { (Status).slideshow }) "$([Ui]::Text($window, $ids.NextChange))"
    wallpaper exit | Out-Null
    Check 'Window: it tells when the tray icon is closed' (Wait-Until { [Ui]::Text($window, $ids.NextChange) -like '*closed*' })
    [Ui]::Click($window, $ids.Toggle)
    Check 'Window: Resume brings it back' (Wait-Until { (Status).running -and [Ui]::Text($window, $ids.NextChange) -like 'Next change*' })
    [Ui]::Click($window, $ids.Startup)
    Check 'Window: startup can be switched off' (Wait-Until { -not (Status).starts_with_windows })
    [Ui]::Click($window, $ids.Startup)
    Check 'Window: startup can be switched on' (Wait-Until { (Status).starts_with_windows })
    wallpaper set green.jpg | Out-Null
    [Ui]::Press($window, $ids.Wallpapers, $keys.Home)
    Start-Sleep -Milliseconds 300
    [Ui]::Click($window, $ids.Show)
    Check 'Window: Set as wallpaper shows the selected image' (Wait-Until { (Current) -eq 'blue.bmp' }) (Current)
    [Ui]::Press($window, $ids.Mode, $keys.Down)
    Check 'Window: the display mode can be chosen' (Wait-Until { (Status).mode -eq 'Fit' }) (Status).mode
    [Ui]::Press($window, $ids.Mode, $keys.Up)
    [Ui]::Press($window, $ids.Interval, $keys.Down)
    Check 'Window: the interval can be chosen' (Wait-Until { (Status).interval_minutes -gt 30 -and (Status).mode -eq 'Fill' }) "$((Status).interval_minutes) minutes"
    [Ui]::Press($window, $ids.Interval, $keys.Up)
    [Ui]::Press($window, $ids.Collections, $keys.Space)
    Check 'Window: a collection can be left out' (Wait-Until { (Status).enabled_collections -eq 1 -and (Status).interval_minutes -eq 30 })
    [Ui]::Press($window, $ids.Collections, $keys.Space)
    Check 'Window: and used again' (Wait-Until { (Status).enabled_collections -eq 2 })
    New-Picture "$repositories\octo\colors\red.png" Red
    [Ui]::Click($window, $ids.Refresh)
    Check 'Window: Refresh downloads what is new' (Wait-Until { (Status).wallpapers -eq 7 }) "$([Ui]::Text($window, $ids.Status))"
    wallpaper add octo/webp | Out-Null
    Wait-Until { [Ui]::Rows($window, $ids.Collections) -eq 3 } | Out-Null
    [Ui]::Press($window, $ids.Collections, $keys.End)
    Wait-Until { [Ui]::Text($window, $ids.WallpapersHeading) -like '*octo/webp*' } | Out-Null
    [Ui]::Click($window, $ids.Remove)
    $question = Wait-Until { [Ui]::Dialog('Wallpaper Manager') -ne 0 }
    $kept = (Status).collections -eq 3
    [Ui]::Click([Ui]::Dialog('Wallpaper Manager'), $ids.Yes)
    $gone = Wait-Until { (Status).collections -eq 2 -and -not (Test-Path "$data\Wallpapers\octo__webp") }
    Check 'Window: Remove asks, then deletes the wallpapers' ($question -and $kept -and $gone) "asked: $question, kept until then: $kept, gone: $gone"
    Enter-Window $window
    [Ui]::Press($window, $ids.Wallpapers, $keys.Home)
    Start-Sleep -Milliseconds 300
    [Ui]::Click($window, $ids.View)
    $gallery = Wait-Window WallpaperManagerGallery
    $name = { ([Ui]::Text($gallery, $ids.Caption) -split '  \|  ')[0] -split '/' | Select-Object -Last 1 }
    $first = & $name
    $shown = Wait-Until { (Find-Color $gallery 0 $pictures[$first]).Share -gt 0.6 }
    Press-Keys $keys.Right
    $second = & $name
    $shown = $shown -and (Wait-Until { (Find-Color $gallery 0 $pictures[$second]).Share -gt 0.6 })
    Press-Keys $keys.Space
    $set = Wait-Until { (Current) -eq $second }
    $caption = [Ui]::Text($gallery, $ids.Caption)
    # When nobody moves the mouse, only the picture is left.
    $alone = Wait-Until { -not [Ui]::IsVisible($gallery, $ids.Act) }
    Save-Screen "$Output\gallery-of-collection.png"
    Press-Keys $keys.Tab
    $back = [Ui]::IsVisible($gallery, $ids.Act)
    Press-Keys $keys.Escape
    $closed = [Ui]::Window('WallpaperManagerGallery') -eq 0
    Check 'Window: Full size shows a wallpaper across the screen, and the next one' ($shown -and $first -ne $second) "$first, $second"
    Check 'Window: from there, it can be set as wallpaper' ($set -and $caption -like '*on the desktop') $caption
    Check 'Window: the buttons go away after a while, Tab brings them back, Escape closes it' ($alone -and $back -and $closed) "gone: $alone, back: $back, closed: $closed"

    # Single wallpapers, picked while browsing. The first ones are only for this PC.
    $picks = 'Cyan', 'Gold', 'Lime', 'Magenta'
    foreach ($color in $picks) { New-Picture "$repositories\octo\more\$($color.ToLower()).png" $color }
    New-Picture "$repositories\me\walls\wallpapers\white.png" White
    $mine = { ((wallpaper list 'My wallpapers' --json | ConvertFrom-Json).name | Sort-Object) -join ' ' }
    $said = { [Ui]::Text($dialog, $ids.Said) }
    $clickOn = { param($Color) $spot = Find-Color $dialog $ids.Previews $Color; [Ui]::Mouse($spot.X, $spot.Y, $false) }
    [Ui]::Click($window, $ids.Add)
    $dialog = Wait-Window WallpaperManagerAdd
    [Ui]::Type($dialog, $ids.Link, 'octo/more')
    Wait-Until { @(Find-Colors $dialog $ids.Previews $picks).Count -eq 4 } | Out-Null
    & $clickOn Cyan
    & $clickOn Gold
    Start-Sleep -Milliseconds 300
    $selected = & $said
    Check 'Browse: a click selects a picture, and both places are the default' ($selected -like '2 selected, *. They go to your repository on GitHub and to this PC.') $selected
    Press-Keys $keys.Ctrl, $keys.A
    $all = & $said
    & $clickOn Lime
    & $clickOn Magenta
    Start-Sleep -Milliseconds 300
    Check 'Browse: Ctrl+A selects all of them, and another click takes one back' ($all -like '4 selected*' -and (& $said) -like '2 selected*') "$all, then $(& $said)"
    Press-Keys $keys.Alt, $keys.T
    Press-Keys $keys.Down
    $where = [Ui]::Text($dialog, $ids.To)
    Save-Screen "$Output\browse-selected.png"
    Press-Keys $keys.Enter
    $done = Wait-Until { (& $said) -eq 'Added 2 wallpapers to My wallpapers.' }
    Check 'Browse: with the keyboard, they go to this PC only' ($done -and $where -eq 'This PC only' -and (& $mine) -eq 'cyan.png gold.png') "$where`: $(& $said) $(& $mine)"
    $loads = & $asked '/raw/octo/more/'
    Check 'Browse: what was shown is not loaded again' ($loads -eq 4) "$loads files loaded"

    # The first one for both places. For that, the program needs to know the repository.
    [Ui]::Press($dialog, $ids.To, $keys.Home)
    & $clickOn Lime
    [Ui]::Click($dialog, $ids.AddChosen)
    $connect = Wait-Window WallpaperManagerConnect
    [Ui]::Type($connect, $ids.OwnLink, 'me/walls')
    [Ui]::Type($connect, $ids.Key, 'wrong')
    [Ui]::Click($connect, $ids.Ok)
    $refused = Wait-Until { [Ui]::Text($connect, $ids.Problem) -like "The key doesn't allow *" }
    Save-Screen "$Output\my-repository.png"
    Check 'Repository: a key without permission is explained' $refused "$([Ui]::Text($connect, $ids.Problem))"
    [Ui]::Type($connect, $ids.Key, 'good-key')
    [Ui]::Click($connect, $ids.Ok)
    $done = Wait-Until { (& $said) -eq 'Added 1 wallpaper to me/walls/wallpapers on GitHub and to My wallpapers.' }
    $same = { param($File) (Get-FileHash "$repositories\octo\more\$File").Hash -eq (Get-FileHash "$repositories\me\walls\wallpapers\$File" -ErrorAction Ignore).Hash }
    Check 'Repository: a wallpaper goes to GitHub and to this PC' ($done -and (& $same lime.png) -and (& $mine) -eq 'cyan.png gold.png lime.png') "$(& $said) $(& $mine)"
    $message = Select-String '^COMMIT' "$Output\requests.txt" | Select-Object -Last 1 -ExpandProperty Line
    Check 'Repository: its history says where the wallpaper comes from' ($message -like '*Add lime.png*From octo/more*/octo/more/blob/c0ffee/lime.png*') $message
    $kept = { @(cmdkey /list) -like '*WallpaperManager:github.com*' }
    $files = @(Get-ChildItem $data -Filter *.json -Force | Select-String 'good-key').Count
    Check 'Repository: Windows keeps the key, not a file' ((& $kept) -and $files -eq 0) "$(& $kept)"

    [Ui]::Press($dialog, $ids.To, $keys.End)
    & $clickOn Magenta
    [Ui]::Click($dialog, $ids.AddChosen)
    $done = Wait-Until { (& $said) -eq 'Added 1 wallpaper to me/walls/wallpapers on GitHub.' }
    Check 'Repository: a wallpaper can go to GitHub only' ($done -and (& $same magenta.png) -and (& $mine) -eq 'cyan.png gold.png lime.png') "$(& $said) $(& $mine)"
    $names = { foreach ($number in 1..4) { [Ui]::SpokenName($dialog, $ids.Previews, $number) } }
    $marked = Wait-Until { @((& $names) -like '*.png, already yours').Count -eq 4 }
    Save-Screen "$Output\browse-own.png"
    Check 'Browse: wallpapers that one has are marked' $marked ((& $names) -join '; ')
    [Ui]::Click($dialog, $ids.Cancel)
    Wait-Until { [Ui]::Window('WallpaperManagerAdd') -eq 0 } | Out-Null
    $row = [Ui]::Text($window, $ids.RepositoryName)
    Check 'Window: it shows the repository and My wallpapers' ($row -eq 'me/walls/wallpapers' -and [Ui]::Rows($window, $ids.Collections) -eq 3) "$row, $([Ui]::Text($window, $ids.WallpapersHeading))"

    # The same with the command line
    $answer = Try-Wallpaper pick https://github.com/octo/nested/blob/main/a/purple.jpg to repository
    $answer += ' ' + (Try-Wallpaper pick https://github.com/octo/nested/blob/main/a/purple.jpg to both)
    Check '9. pick adds a single wallpaper' ($answer -eq 'Added 1 wallpaper to me/walls/wallpapers on GitHub. Added 1 wallpaper to My wallpapers.') $answer
    $answer = Try-Wallpaper repository none
    $gone = -not (& $kept)
    $answer += ' ' + (Try-Wallpaper pick https://github.com/octo/more/blob/main/gold.png to repository)
    Check '9. repository none forgets the repository and the key' ($gone -and $LASTEXITCODE -eq 1 -and $answer -like "*no longer connected*haven't connected*") $answer
    $answer = 'good-key' | Try-Wallpaper repository me/walls
    Check '9. repository connects it again' ($LASTEXITCODE -eq 0 -and $answer -like '*settings/personal-access-tokens/new?*Connected. Wallpapers you pick are added to me/walls/wallpapers.' -and (& $kept)) $answer
    $answer = 'good-key' | Try-Wallpaper repository me/old-walls
    $answer += ' ' + (Try-Wallpaper pick https://github.com/octo/colors/blob/main/blue.bmp to repository)
    Check '9. A repository that has another name by now is still found' ($answer -like '*Added 1 wallpaper to me/old-walls/wallpapers on GitHub.' -and
        (Test-Path "$repositories\me\walls\wallpapers\blue.bmp")) $answer
    wallpaper remove 'My wallpapers' | Out-Null
    Wait-Until { [Ui]::Rows($window, $ids.Collections) -eq 2 } | Out-Null

    $spoken = foreach ($name in 'Collections', 'Add', 'Refresh', 'Remove', 'Wallpapers', 'Show', 'View', 'Toggle', 'Next', 'Interval', 'Mode', 'Startup', 'Repository') {
        "$name '$(try { [Ui]::SpokenName($window, $ids[$name]) } catch { Note "$name`: $_" })'"
    }
    Check 'Window: every control has a name for screen readers' (-not ($spoken -like "* ''")) ($spoken -join ', ')
    Start-Sleep 1
    Save-Screen "$Output\window-again.png"
    $process = Get-Process WallpaperManager | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    $process.Refresh()
    Note ('Memory with the window open: {0:n1} MB private, {1:n1} MB working set' -f ($process.PrivateMemorySize64 / 1MB), ($process.WorkingSet64 / 1MB))
    [Ui]::Close($window)
    Check 'Window: closing it ends its process and keeps the tray' ($process.WaitForExit(5000) -and (Status).running)

    # The shell restarts now and then. The icon must come back. Windows 11 hides new icons behind
    # an arrow until the user decides otherwise.
    Get-ChildItem 'HKCU:\Control Panel\NotifyIconSettings' -ErrorAction Ignore | Where-Object { $_.GetValue('ExecutablePath') -like '*WallpaperManager.exe' } |
        Set-ItemProperty -Name IsPromoted -Value 1
    $tray = Tray
    Stop-Process -Name explorer -Force
    Wait-Until -Seconds 20 { Get-Process explorer -ErrorAction Ignore } | Out-Null
    Start-Sleep 5
    $before = Current
    wallpaper next | Out-Null
    $icon = [Ui]::Window('WallpaperManagerTray')
    $back = Wait-Until { [Ui]::IconPlace($icon) }
    Check 'The icon and the slideshow survive a restart of Explorer' ((Tray).Id -eq $tray.Id -and (Current) -ne $before -and [Ui]::Responds($icon) -and $back) "icon: $back"
    Clear-Desktop
    Save-Screen "$Output\desktop.png"
    Note "Background after a restart of Explorer: $(Get-Background)"

    # The icon, used the way a person would
    if ($back) {
        $place = [Ui]::IconPlace($icon)
        [Ui]::Mouse($place[0], $place[1], $false)
        Check 'Icon: a click opens the window' (Wait-Until { [Ui]::Window('WallpaperManagerWindow') -ne 0 }) "at $place"
        [Ui]::Close([Ui]::Window('WallpaperManagerWindow'))
        Wait-Until { [Ui]::Window('WallpaperManagerWindow') -eq 0 } | Out-Null
        $before = Current
        $opened = Use-Menu 0x4E # Next
        Check 'Icon: its menu has the next wallpaper' ($opened -and (Wait-Until { (Current) -ne $before })) "menu: $opened"
        $opened = Use-Menu 0x50 # Pause
        Check 'Icon: its menu pauses the slideshow' ($opened -and (Wait-Until { -not (Status).slideshow })) "menu: $opened"
        $paused = -not (Status).slideshow
        $opened = Use-Menu 0x52 # Resume
        Check 'Icon: its menu resumes the slideshow' ($paused -and $opened -and (Wait-Until { (Status).slideshow })) "menu: $opened"
        $opened = Use-Menu 0x58 # Exit
        Check 'Icon: its menu ends the program' ($opened -and (Wait-Until { -not (Tray) })) "menu: $opened"
    }

    # 10. Resources: waiting for the next change
    wallpaper exit | Out-Null
    Start-Process "$programs\WallpaperManager.exe" '--tray'
    Wait-Until { (Status).running } | Out-Null
    # The tray icon looks at the monitors when it starts and again 15 seconds later.
    Start-Sleep 20
    $tray = Tray
    $cpu = $tray.TotalProcessorTime.TotalMilliseconds
    Note ('CPU time for the start and two looks at the monitors: {0:n0} ms' -f $cpu)
    Start-Sleep 45
    $tray.Refresh()
    $used = $tray.TotalProcessorTime.TotalMilliseconds - $cpu
    $private = $tray.PrivateMemorySize64 / 1MB
    Check '10. No CPU time is used while waiting' ($used -lt 20) ('{0:n0} ms in 45 s' -f $used)
    Check '10. Memory while waiting is small' ($private -lt 15) ('{0:n1} MB private, {1:n1} MB working set, {2} threads' -f $private, ($tray.WorkingSet64 / 1MB), $tray.Threads.Count)
    if ($HalfHour) {
        wallpaper interval 30m | Out-Null
        wallpaper next | Out-Null
        $before = Status
        $tray.Refresh()
        $cpu = $tray.TotalProcessorTime.TotalMilliseconds
        # Look at the file rather than ask the program, to leave the tray completely alone.
        $changed = { [long] ((Get-Content "$data\state.json" -Raw | ConvertFrom-Json).changed) }
        Start-Sleep (29 * 60)
        $early = (& $changed) -ne $before.last_change
        Wait-Until -Seconds 120 { (& $changed) -ne $before.last_change } | Out-Null
        $after = & $changed
        $waited = $after - $before.last_change
        Check '6. In real time, too, the wallpaper changes after 30 minutes' (-not $early -and $waited -ge 1800 -and $waited -lt 1830) "$waited s, $($before.current) to $((Status).current)"
        $tray.Refresh()
        $used = $tray.TotalProcessorTime.TotalMilliseconds - $cpu
        Check '10. Half an hour with one change takes next to no CPU time' ($used -lt 1000) ('{0:n0} ms, {1:n1} MB private, {2:n1} MB working set' -f $used, ($tray.PrivateMemorySize64 / 1MB), ($tray.WorkingSet64 / 1MB))
    }

    Copy-Item $Package "$Output\unpacked" -Recurse
    foreach ($from in "$Output\unpacked", $programs) {
        & powershell -NoProfile -ExecutionPolicy Bypass -Command "Set-Location '$from'; .\install.ps1 -Quiet"
        $kept = $LASTEXITCODE -eq 0 -and (Wait-Until { (Status).running }) -and (Status).starts_with_windows -and (Status).collections -eq 2
        Check 'Installing again while it is running keeps everything' $kept "from $from"
        if ($from -ne $programs) {
            Remove-Item $from -Recurse -Force -ErrorAction Ignore
            Check 'The unpacked download can be deleted while it is running' (-not (Test-Path $from))
        }
    }

    # 11. Uninstalling, first while a command waits for a server that never answers
    $silent = New-Object System.Net.Sockets.TcpListener ([System.Net.IPAddress]::Loopback, 8097)
    $silent.Start()
    $github = $env:WALLPAPER_GITHUB_SERVER
    $env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8097'
    $busy = Start-Process "$programs\wallpaper.exe" 'search colors' -PassThru -WindowStyle Hidden
    $env:WALLPAPER_GITHUB_SERVER = $github
    Start-Sleep 1
    & powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -DeleteWallpapers -Quiet
    Check 'Uninstalling waits for a busy command and until then changes nothing' ($LASTEXITCODE -ne 0 -and -not $busy.HasExited -and (Status).running -and (Status).starts_with_windows -and (Status).collections -eq 2)
    Stop-Process $busy
    $silent.Stop()

    # Then keeping the wallpapers, which are in a folder with something else in it
    $chosen = "$Output\chosen"
    wallpaper folder $chosen | Out-Null
    'Mine' | Set-Content "$chosen\mine.txt"
    $wallpapers = (Status).wallpapers
    function Get-Traces {
        @($programs, "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Wallpaper Manager.lnk") | Where-Object { Test-Path $_ }
        (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').WallpaperManager
        [Environment]::GetEnvironmentVariable('Path', 'User') -split ';' -like '*WallpaperManager*'
        (Tray).Path
    }
    $said = (& powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -Quiet) -join ' '
    $traces = @(Get-Traces | Where-Object { $_ })
    Check 'Uninstalling removes the program and says where the wallpapers are' (-not $traces -and $said -like "*$data*" -and $said -like "*$chosen*") "$traces$said"
    Check 'Uninstalling leaves no key behind' (-not (& $kept)) "$(& $kept)"
    & powershell -NoProfile -ExecutionPolicy Bypass -File "$Package\install.ps1" -Quiet
    Check 'Installing again finds the wallpapers and settings' ((Status).collections -eq 2 -and (Status).wallpapers -eq $wallpapers -and (Status).folder -eq $chosen) "$wallpapers wallpapers"

    # And finally everything
    $said = (& powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -DeleteWallpapers -Quiet) -join ' '
    $traces = @(Get-Traces | Where-Object { $_ }) + @(Get-ChildItem $data, $chosen -Recurse -Force -ErrorAction Ignore | ForEach-Object FullName)
    Check 'Uninstalling can remove everything except what is not ours' ("$traces" -eq "$chosen\mine.txt" -and -not (Test-Path $data) -and $said -notlike '*still in*') "$traces $said"

    # 12. The installer the way a new user meets it. It has a question, but only once.
    'n' | & "$Package\install.cmd" | Out-Null
    [Ui]::Close((Wait-Window WallpaperManagerWindow))
    $answers = @(wallpaper startup)
    'y' | & "$Package\install.cmd" | Out-Null
    $answers += wallpaper startup
    Check 'The installer asks only once whether to start with Windows' (@($answers -like '*off').Count -eq 2) ($answers -join ', ')

    # Windows holds on to the file of a program for a moment after it has ended. Here, the moment is a long one.
    foreach ($what in 'Updating', 'Uninstalling') {
        $options = if ($what -eq 'Updating') { '-Quiet' } else { '-Uninstall -DeleteWallpapers -Quiet' }
        $file = [IO.File]::Open("$programs\WallpaperManager.exe", 'Open', 'Read', 'Read')
        $installer = Start-Process powershell "-NoProfile -ExecutionPolicy Bypass -File `"$Package\install.ps1`" $options" -PassThru -WindowStyle Hidden
        $null = $installer.Handle # Or else its exit code would be lost.
        Start-Sleep 4
        $file.Close()
        $done = $installer.WaitForExit(20000) -and $installer.ExitCode -eq 0 -and (Test-Path $programs) -eq ($what -eq 'Updating')
        Check "$what waits for files that are still in use" $done "exit code $($installer.ExitCode)"
    }
}
catch {
    Check 'The test itself' $false "$_ $($_.ScriptStackTrace)"
    try { Save-Screen "$Output\failure.png" } catch { Write-Host "No screenshot: $_" }
}
finally {
    Stop-Process $server -ErrorAction Ignore
}

exit (Publish-Results 'End-to-end test' "$Output\results.txt")
