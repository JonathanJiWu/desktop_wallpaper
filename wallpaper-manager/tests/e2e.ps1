<#
.SYNOPSIS
    Tests a package from start to finish on a real Windows desktop.

.DESCRIPTION
    Installs the package, downloads wallpapers from a stand-in for GitHub, looks at what is really
    on the desktop, uses the window and the command line, measures CPU and memory, and
    uninstalls. It changes the wallpaper and the user's settings, so run it on a machine that
    doesn't matter, such as a GitHub Actions runner.

.PARAMETER Package
    Folder with the two programs and install.ps1.

.PARAMETER Output
    Folder for the results and screenshots.

.PARAMETER HalfHour
    Also waits for a real change after 30 minutes.
#>
param([Parameter(Mandatory)] [string] $Package, [Parameter(Mandatory)] [string] $Output, [switch] $HalfHour)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes
$Output = (New-Item $Output -ItemType Directory -Force).FullName
$results = New-Object System.Collections.Generic.List[string]
$programs = "$env:LOCALAPPDATA\Programs\WallpaperManager"
$data = "$env:LOCALAPPDATA\WallpaperManager"

# --- Helpers ---

function Check([string] $What, $Ok, [string] $Detail) {
    $line = "$(if ($Ok) { 'PASS' } else { 'FAIL' })  $What$(if ($Detail) { "  [$Detail]" })"
    Write-Host $line
    $results.Add($line)
}

function Note([string] $Text) { Write-Host $Text; $results.Add("      $Text") }

# The names of the parameters are visible to the script block, so they must not hide its own.
function Wait-Until([scriptblock] $WaitFor, [double] $Seconds = 10) {
    $waitEnd = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $waitEnd) { if (& $WaitFor) { return $true }; Start-Sleep -Milliseconds 100 }
    return [bool] (& $WaitFor)
}

# Runs a command that may fail and returns everything it says. Windows PowerShell would otherwise
# end the script at the first line of an error message.
function Try-Wallpaper {
    $ErrorActionPreference = 'Continue'
    (& wallpaper @args 2>&1 | ForEach-Object { "$_" }) -join ' '
}

function Status { wallpaper status --json | ConvertFrom-Json }
function Current { Split-Path (Status).current -Leaf }
function Tray { Get-Process WallpaperManager -ErrorAction Ignore | Where-Object { $_.MainWindowHandle -eq 0 } | Select-Object -First 1 }

function New-Picture([string] $Path, [string] $Color, [int] $Width = 1600, [int] $Height = 900) {
    New-Item (Split-Path $Path) -ItemType Directory -Force | Out-Null
    $bitmap = New-Object System.Drawing.Bitmap $Width, $Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.Clear([System.Drawing.Color]::FromName($Color))
    $format = @{ '.png' = 'Png'; '.jpg' = 'Jpeg'; '.bmp' = 'Bmp' }[[IO.Path]::GetExtension($Path)]
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::$format)
    $graphics.Dispose(); $bitmap.Dispose()
}

function Get-Screen {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bitmap = New-Object System.Drawing.Bitmap $area.Width, $area.Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $graphics.Dispose()
    $bitmap
}

function Save-Screen([string] $Name) { $screen = Get-Screen; $screen.Save("$Output\$Name.png"); $screen.Dispose() }

# Operates the controls of a window by their numbers in src/bin/WallpaperManager.
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class Ui {
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr FindWindow(string windowClass, string title);
    [DllImport("user32.dll")] static extern IntPtr GetDlgItem(IntPtr window, int id);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr window, uint message, IntPtr a, IntPtr b);
    [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr a, IntPtr b);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr a, string b);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr window, uint message, IntPtr a, StringBuilder b);

    [StructLayout(LayoutKind.Sequential)] struct Point { public int X, Y; }
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr window, uint which);
    [DllImport("user32.dll")] static extern bool ShowWindow(IntPtr window, int how);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder text, int size);

    // The top-level window that can be seen at a place on the screen, and what it is.
    public static IntPtr At(int x, int y) { return GetAncestor(WindowFromPoint(new Point { X = x, Y = y }), 2); }
    public static string Name(IntPtr window) {
        StringBuilder name = new StringBuilder(200), title = new StringBuilder(200);
        GetClassName(window, name, name.Capacity);
        SendMessage(window, 0xD, (IntPtr) title.Capacity, title);
        return name + " '" + title + "'";
    }
    public static bool IsDesktop(IntPtr window) { return Name(window).StartsWith("Progman") || Name(window).StartsWith("WorkerW"); }
    public static void Minimize(IntPtr window) { ShowWindow(window, 6); }
    public static void Close(IntPtr window) { PostMessage(window, 0x10, IntPtr.Zero, IntPtr.Zero); }

    public static IntPtr Window(string windowClass) { return FindWindow(windowClass, null); }
    public static void Click(IntPtr window, int id) { PostMessage(GetDlgItem(window, id), 0xF5, IntPtr.Zero, IntPtr.Zero); }
    public static void Type(IntPtr window, int id, string text) { SendMessage(GetDlgItem(window, id), 0xC, IntPtr.Zero, text); }
    public static void Enter(IntPtr window, int id) { PostMessage(GetDlgItem(window, id), 0x100, (IntPtr) 13, IntPtr.Zero); }
    public static int Rows(IntPtr window, int id) { return (int) SendMessage(GetDlgItem(window, id), 0x1004, IntPtr.Zero, IntPtr.Zero); }
    public static string Text(IntPtr window, int id) {
        StringBuilder text = new StringBuilder(1000);
        SendMessage(GetDlgItem(window, id), 0xD, (IntPtr) text.Capacity, text);
        return text.ToString();
    }
}
'@
# Gets everything out of the way that would hide the desktop.
function Clear-Desktop {
    [Ui]::Close([Ui]::Window('WallpaperManagerWindow'))
    (New-Object -ComObject Shell.Application).MinimizeAll()
    Start-Sleep 2
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    foreach ($try in 1..8) {
        $cover = foreach ($spot in (0.5, 0.5), (0.98, 0.05), (0.7, 0.7)) {
            $window = [Ui]::At([int] ($area.Width * $spot[0]), [int] ($area.Height * $spot[1]))
            if (-not [Ui]::IsDesktop($window)) { $window }
        }
        if (-not $cover) { return }
        foreach ($window in $cover) {
            Note "The desktop is hidden by $([Ui]::Name($window))"
            if ($try -le 4) { [Ui]::Minimize($window) } else { [Ui]::Close($window) }
        }
        Start-Sleep 1
    }
}

# Whether the desktop has a color at a place given in fractions of the screen.
function Test-Desktop([string] $Color, [double] $X = 0.5, [double] $Y = 0.5, [double] $Seconds = 10) {
    $expected = [System.Drawing.Color]::FromName($Color)
    Wait-Until -Seconds $Seconds {
        $screen = Get-Screen
        $actual = $screen.GetPixel([int] ($screen.Width * $X), [int] ($screen.Height * $Y))
        $screen.Dispose()
        $script:seen = "$($actual.R),$($actual.G),$($actual.B)"
        ([Math]::Abs($actual.R - $expected.R) + [Math]::Abs($actual.G - $expected.G) + [Math]::Abs($actual.B - $expected.B)) -lt 30
    }
}

$ids = @{
    Collections = 101; Add = 102; Refresh = 103; WallpapersHeading = 110; Wallpapers = 111; Toggle = 122; Next = 124; NextChange = 127
    Startup = 141; Status = 150; Link = 201; Results = 204; Ok = 1
}

function Wait-Window([string] $Class) {
    Wait-Until { [Ui]::Window($Class) -ne 0 } | Out-Null
    [Ui]::Window($Class)
}

Add-Type -Namespace Native -Name Keyboard -MemberDefinition @'
[DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
'@
function Press-Keys([byte[]] $Keys) {
    foreach ($key in $Keys) { [Native.Keyboard]::keybd_event($key, 0, 0, [UIntPtr]::Zero) }
    [array]::Reverse($Keys)
    foreach ($key in $Keys) { [Native.Keyboard]::keybd_event($key, 0, 2, [UIntPtr]::Zero) }
    Start-Sleep 2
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
    'orange.png' = 'Orange'; 'purple.jpg' = 'Purple'; 'small.png' = 'Magenta'
}
$repositories = Join-Path $Output 'github'
foreach ($name in 'red.png', 'green.jpg', 'blue.bmp') { New-Picture "$repositories\octo\colors\$name" $pictures[$name] }
'Not an image' | Set-Content "$repositories\octo\colors\README.md"
New-Picture "$repositories\octo\nested\a\b\orange.png" Orange
New-Picture "$repositories\octo\nested\a\purple.jpg" Purple
New-Picture "$repositories\octo\nested\small.png" Magenta 200 150
New-Picture "$repositories\octo\nested\.github\banner.png" White
$webp = 'UklGRnQKAABXRUJQVlA4IGgKAAAwNgGdASpABoQDPpFIoU0lpCMiIAgAsBIJaW7hd2Ee3AAAE9gHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZMQAA/v+rtv//na2GIHsf//3T1/3T1/3T1/J3imwIAA9B+wIABmQIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='
New-Item "$repositories\octo\webp" -ItemType Directory -Force | Out-Null
[IO.File]::WriteAllBytes("$repositories\octo\webp\cyan.webp", [Convert]::FromBase64String($webp))

$env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8099'
$server = Start-Process python -ArgumentList "`"$PSScriptRoot\mock_github.py`" `"$repositories`" 8099" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$Output\requests.txt"

try {
    $system = Get-CimInstance Win32_OperatingSystem
    Note "$($system.Caption) $($system.Version), $env:PROCESSOR_ARCHITECTURE, PowerShell $($PSVersionTable.PSVersion)"
    Note "Screen $([System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Size), Explorer running: $([bool] (Get-Process explorer -ErrorAction Ignore))"

    # 1. Install and launch
    & powershell -NoProfile -ExecutionPolicy Bypass -File "$Package\install.ps1" -Quiet -Startup On
    Check '1. The installer succeeds without administrator rights' ($LASTEXITCODE -eq 0)
    $env:Path = "$([Environment]::GetEnvironmentVariable('Path', 'Machine'));$([Environment]::GetEnvironmentVariable('Path', 'User'))"
    Check '1. The wallpaper command is on the Path' ((Get-Command wallpaper -ErrorAction Ignore).Source -eq "$programs\wallpaper.exe")
    Check '1. There is a Start menu shortcut' (Test-Path "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Wallpaper Manager.lnk")
    $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').WallpaperManager
    Check '1. It starts with Windows' ($run -eq "`"$programs\WallpaperManager.exe`" --tray") $run
    Check '1. The tray process is running' (Wait-Until { (Status).running })
    $size = (Get-ChildItem $programs | Measure-Object Length -Sum).Sum / 1MB
    Check '1. The program is small' ($size -lt 3) ('{0:n1} MB on disk' -f $size)

    $watch = [Diagnostics.Stopwatch]::StartNew()
    Start-Process "$programs\WallpaperManager.exe"
    $window = Wait-Window WallpaperManagerWindow
    Check '1. The window opens' ($window -ne 0) "$($watch.ElapsedMilliseconds) ms, including the time to notice"

    # 2. and 3. Add repositories, one with each interface
    $answer = wallpaper add https://github.com/octo/colors
    Check '2. A repository is added with the command line' ($LASTEXITCODE -eq 0) ($answer -join ' ')
    [Ui]::Click($window, $ids.Add)
    $dialog = Wait-Window WallpaperManagerAdd
    Check '2. The dialog lists public repositories' (Wait-Until { [Ui]::Rows($dialog, $ids.Results) -eq 3 }) "$([Ui]::Rows($dialog, $ids.Results)) found"
    [Ui]::Type($dialog, $ids.Link, 'only words')
    [Ui]::Enter($dialog, $ids.Link)
    Check '2. Enter searches for words' (Wait-Until { Select-String 'q=only%20words' "$Output\requests.txt" -Quiet })
    [Ui]::Type($dialog, $ids.Link, 'https://github.com/octo/nested/tree/main')
    Save-Screen 'add-dialog'
    [Ui]::Click($dialog, $ids.Ok)
    Check '2. A repository is added with the window' (Wait-Until { (wallpaper list --json | ConvertFrom-Json).Count -eq 2 })
    Check '3. All images are downloaded' (Wait-Until { (Status).wallpapers -eq 6 }) "$((Status).wallpapers) wallpapers"
    $files = Get-ChildItem "$data\Wallpapers" -Recurse -File | Where-Object Name -notlike '.*' | ForEach-Object Name | Sort-Object
    Check '3. Only images are downloaded' (($files -join ' ') -eq 'blue.bmp green.jpg orange.png purple.jpg red.png small.png') ($files -join ' ')

    # 4. The right collection
    $lists = foreach ($name in 'octo/colors', 'octo/nested') { (wallpaper list $name --json | ConvertFrom-Json).name -join ' ' }
    Check '4. Each collection has its own wallpapers' (($lists -join ' | ') -eq 'blue.bmp green.jpg red.png | a/b/orange.png a/purple.jpg small.png') ($lists -join ' | ')
    $shown = Wait-Until { [Ui]::Rows($window, $ids.Collections) -eq 2 -and [Ui]::Rows($window, $ids.Wallpapers) -eq 3 }
    Check '4. The window shows them' $shown "$([Ui]::Text($window, $ids.WallpapersHeading))"
    Start-Sleep 2
    Save-Screen 'window'

    # 5. Fill, and the other modes
    Clear-Desktop
    Save-Screen 'cleared'
    $desktop = 'HKCU:\Control Panel\Desktop'
    foreach ($name in 'red.png', 'green.jpg', 'blue.bmp') {
        wallpaper set $name | Out-Null
        Check "5. $name appears on the desktop" (Test-Desktop $pictures[$name]) "expected $($pictures[$name]), saw $seen"
    }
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
            $middle = Test-Desktop Magenta 0.5 0.5
            Check '5. Center leaves a small image small' ($middle -and -not (Test-Desktop Magenta 0.98 0.05 1)) "corner $seen"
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
    $wallpapers = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\Wallpapers'
    $type = (Get-ItemProperty $wallpapers -ErrorAction Ignore).BackgroundType
    Set-ItemProperty $wallpapers BackgroundType 3 -Type DWord
    wallpaper set red.png | Out-Null
    Start-Sleep 1
    Note "Windows Spotlight: background type was '$type', then 3 for Spotlight, and is $((Get-ItemProperty $wallpapers).BackgroundType) after setting a wallpaper"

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
    Check '7. A new interval is used at once' (Wait-Until -Seconds 75 { (Status).last_change -ne $changes }) 'after 1 minute'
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
    [Ui]::Click($window, $ids.Startup)
    Check 'Window: startup can be switched off' (Wait-Until { -not (Status).starts_with_windows })
    [Ui]::Click($window, $ids.Startup)
    Check 'Window: startup can be switched on' (Wait-Until { (Status).starts_with_windows })
    # What a screen reader has to work with.
    $elements = [System.Windows.Automation.AutomationElement]::FromHandle($window).FindAll('Descendants', [System.Windows.Automation.Condition]::TrueCondition)
    $names = $elements | ForEach-Object { "$($_.Current.ControlType.ProgrammaticName -replace '.*\.') '$($_.Current.Name)'" }
    Note "Accessibility: $($names -join ', ')"
    Start-Sleep 1
    Save-Screen 'window-again'
    $process = Get-Process WallpaperManager | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
    $process.Refresh()
    Note ('Memory with the window open: {0:n1} MB private, {1:n1} MB working set' -f ($process.PrivateMemorySize64 / 1MB), ($process.WorkingSet64 / 1MB))
    $process.CloseMainWindow() | Out-Null
    Check 'Window: closing it ends its process and keeps the tray' ($process.WaitForExit(5000) -and (Status).running)

    # The shell restarts now and then. The icon must come back.
    $tray = Tray
    Stop-Process -Name explorer -Force
    Wait-Until -Seconds 20 { Get-Process explorer -ErrorAction Ignore } | Out-Null
    Start-Sleep 5
    $before = Current
    wallpaper next | Out-Null
    Check 'The slideshow survives a restart of Explorer' ((Tray).Id -eq $tray.Id -and (Current) -ne $before)
    Save-Screen 'desktop'

    # 10. Resources: a minute of waiting, then a few changes
    wallpaper exit | Out-Null
    Start-Process "$programs\WallpaperManager.exe" '--tray'
    Wait-Until { (Status).running } | Out-Null
    Start-Sleep 5
    $tray = Tray
    $cpu = $tray.TotalProcessorTime.TotalMilliseconds
    Start-Sleep 45
    $tray.Refresh()
    $used = $tray.TotalProcessorTime.TotalMilliseconds - $cpu
    $private = $tray.PrivateMemorySize64 / 1MB
    Check '10. No CPU time is used while waiting' ($used -lt 20) ('{0:n0} ms in 45 s' -f $used)
    Check '10. Memory while waiting is small' ($private -lt 15) ('{0:n1} MB private, {1:n1} MB working set, {2} threads' -f $private, ($tray.WorkingSet64 / 1MB), $tray.Threads.Count)
    # Let the tray itself change the wallpaper by making it overdue again and again.
    $cpu = $tray.TotalProcessorTime.TotalMilliseconds
    $times = 5
    foreach ($number in 1..$times) {
        $state = Get-Content "$data\state.json" -Raw
        $state -replace '"changed": \d+', '"changed": 1000' | Set-Content "$data\state.json" -Encoding Ascii
        wallpaper enable octo/colors | Out-Null
        Wait-Until { (Status).last_change -gt 1000 } | Out-Null
    }
    Start-Sleep 3
    $tray.Refresh()
    $used = ($tray.TotalProcessorTime.TotalMilliseconds - $cpu) / $times
    Check '10. A change of wallpaper takes little CPU time' ($used -lt 500) ('{0:n0} ms each' -f $used)
    $private = $tray.PrivateMemorySize64 / 1MB
    Check '10. Memory stays small after changing wallpapers' ($private -lt 20) ('{0:n1} MB private, {1:n1} MB working set' -f $private, ($tray.WorkingSet64 / 1MB))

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

    # Remove everything again
    & powershell -NoProfile -ExecutionPolicy Bypass -File "$programs\install.ps1" -Uninstall -DeleteWallpapers -Quiet
    $left = @($programs, $data, "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Wallpaper Manager.lnk") | Where-Object { Test-Path $_ }
    $run = (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').WallpaperManager
    $onPath = [Environment]::GetEnvironmentVariable('Path', 'User') -like '*WallpaperManager*'
    Check 'Uninstalling leaves nothing behind' (-not $left -and -not $run -and -not $onPath -and -not (Tray)) ($left -join ', ')
}
catch {
    Check 'The test itself' $false "$_ $($_.ScriptStackTrace)"
    try { Save-Screen 'failure' } catch { Write-Host "No screenshot: $_" }
}
finally {
    Stop-Process $server -ErrorAction Ignore
}

$failed = @($results | Where-Object { $_ -like 'FAIL*' })
$summary = "$($results.Count - $failed.Count) lines without problems, $($failed.Count) failures"
$results + $summary | Set-Content "$Output\results.txt" -Encoding UTF8
if ($env:GITHUB_ACTIONS) {
    # Shown on the page of the workflow run, which cuts off long texts.
    $part = ''
    foreach ($line in @($results) + $summary) {
        if (($part + $line).Length -gt 3500) { Write-Host "::notice title=End-to-end test::$part"; $part = '' }
        $part += "$line%0A"
    }
    Write-Host "::notice title=End-to-end test::$part"
}
Write-Host $summary
exit $failed.Count
