<#
.SYNOPSIS
    Tests wallpapers on two monitors on a real Windows desktop.

.DESCRIPTION
    Plugs in a virtual monitor, turns, moves, scales and unplugs it, and looks at what is really on
    each monitor. It installs a driver that is only meant for tests and changes the user's settings,
    so run it on a machine that doesn't matter, such as a GitHub Actions runner.

.PARAMETER Package
    Folder with the two programs.

.PARAMETER Driver
    Folder with Microsoft's sample of a virtual monitor, IddSampleDriver and IddSampleApp.

.PARAMETER Output
    Folder for the results and screenshots.
#>
param([Parameter(Mandatory)] [string] $Package, [Parameter(Mandatory)] [string] $Driver, [Parameter(Mandatory)] [string] $Output)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\desktop.ps1"
$Output = (New-Item $Output -ItemType Directory -Force).FullName
$program = (Resolve-Path "$Package\wallpaper.exe").Path
$data = "$env:LOCALAPPDATA\WallpaperManager"
function wallpaper { & $program @args }
function Status { wallpaper status --json | ConvertFrom-Json }
function Tray { Get-Process WallpaperManager -ErrorAction Ignore | Where-Object { $_.MainWindowHandle -eq 0 } | Select-Object -First 1 }

# --- Monitors ---

Add-Type @'
using System;
using System.Runtime.InteropServices;

public static class Display {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Mode {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Device;
        public short SpecVersion, DriverVersion, Size, DriverExtra;
        public int Fields, X, Y, Orientation, FixedOutput;
        public short Color, Duplex, YResolution, TTOption, Collate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Form;
        public short LogPixels;
        public int BitsPerPel, Width, Height, Flags, Frequency, A, B, C, D, E, F, G, H;
    }
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettings(string device, int number, ref Mode mode);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int ChangeDisplaySettingsEx(string device, ref Mode mode, IntPtr window, int flags, IntPtr extra);

    // What a person would do in the settings: turn a monitor by so many quarters, choose its
    // resolution, and move it to the left or right. Returns 0 if Windows agrees.
    public static int Set(string device, int width, int height, int quarters, int left) {
        Mode mode = new Mode();
        mode.Size = (short) Marshal.SizeOf(typeof(Mode));
        EnumDisplaySettings(device, -1, ref mode);
        mode.Width = width; mode.Height = height; mode.Orientation = quarters; mode.X = left; mode.Y = 0;
        mode.Fields = 0x20 | 0x80 | 0x80000 | 0x100000;
        return ChangeDisplaySettingsEx(device, ref mode, IntPtr.Zero, 1, IntPtr.Zero);
    }

    [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(int which, out int paths, out int modes);
    [DllImport("user32.dll")] static extern int QueryDisplayConfig(int which, ref int paths, [In, Out] int[] path, ref int modes, [In, Out] int[] mode, IntPtr topology);
    [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo([In, Out] int[] question);
    [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo([In, Out] int[] change);

    // The same for its scale, in steps from what Windows recommends: 100, 125, 150 %. This isn't
    // documented, but it is how the settings do it.
    public static int Scale(string device, int steps) {
        int paths, modes;
        GetDisplayConfigBufferSizes(2, out paths, out modes);
        int[] path = new int[paths * 18], mode = new int[modes * 16];
        QueryDisplayConfig(2, ref paths, path, ref modes, mode, IntPtr.Zero);
        for (int i = 0; i < paths * 18; i += 18) {
            int[] source = new int[21];
            source[0] = 1; source[1] = 84; source[2] = path[i]; source[3] = path[i + 1]; source[4] = path[i + 2];
            DisplayConfigGetDeviceInfo(source);
            char[] name = new char[32];
            Buffer.BlockCopy(source, 20, name, 0, 64);
            if (new string(name).Split('\0')[0] != device) continue;
            return DisplayConfigSetDeviceInfo(new int[] { -4, 24, path[i], path[i + 1], path[i + 2], steps });
        }
        return -1;
    }

    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
}
'@
# Otherwise Windows would tell this script that a monitor with a larger scale has fewer pixels.
[Display]::SetThreadDpiAwarenessContext([IntPtr] -4) | Out-Null

# From left to right. .NET remembers the monitors of the beginning unless it is made to look again.
function Get-Monitors {
    [System.Windows.Forms.Screen].GetField('screens', 'NonPublic, Static').SetValue($null, $null)
    [System.Windows.Forms.Screen]::AllScreens | Sort-Object { $_.Bounds.Left }
}

function Connect-Monitor {
    $script:plug = Start-Process "$Driver\IddSampleApp.exe" -PassThru -WindowStyle Minimized
    $script:plugged = [Diagnostics.Stopwatch]::StartNew()
    if (-not (Wait-Until { @(Get-Monitors).Count -eq 2 } 30)) { throw "The second monitor didn't appear." }
}

function Disconnect-Monitor {
    Stop-Process $plug -Force
    if (-not (Wait-Until { @(Get-Monitors).Count -eq 1 })) { throw "The second monitor didn't disappear." }
}

# Places the second monitor on the right or the left of the first, upright or not.
function Set-Monitor([switch] $Upright, [switch] $Left) {
    $second = Get-Monitors | Where-Object { -not $_.Primary }
    $width, $height, $quarters = if ($Upright) { 1080, 1920, 1 } else { 1920, 1080, 0 }
    $x = if ($Left) { -$width } else { [System.Windows.Forms.Screen]::PrimaryScreen.Bounds.Width }
    $answer = [Display]::Set($second.DeviceName, $width, $height, $quarters, $x)
    if ($answer) { throw "Windows doesn't want the second monitor like that: $answer" }
}

# --- Pictures ---

# Their colors tell them apart, and their folders are how they are meant to be seen.
$pictures = [ordered] @{
    'wide/red.png' = 'Red'; 'wide/green.png' = 'Green'; 'wide/blue.png' = 'Blue'; 'wide/yellow.png' = 'Yellow'
    'tall/orange.png' = 'Orange'; 'tall/purple.png' = 'Purple'; 'tall/cyan.png' = 'Cyan'; 'tall/magenta.png' = 'Magenta'
}
$repositories = Join-Path $Output 'github'
foreach ($name in $pictures.Keys) {
    $width, $height = if ($name -like 'wide/*') { 2560, 1440 } else { 1440, 2560 }
    New-Picture "$repositories\octo\mixed\$($name -replace '/', '\')" $pictures[$name] $width $height
}

# Which pictures can be seen on the monitors, from left to right. Other windows may be in the way, so
# it looks at two places, and at the second only if the first has none of the colors.
function Get-Seen {
    # GitHub's machine with Windows 11 opens a terminal with wsl now and then, which covers a lot.
    if ($terminal = Get-Process wsl -ErrorAction Ignore) {
        $terminal | Stop-Process -Force -ErrorAction Ignore
        Note 'Closed a terminal that this machine had opened by itself'
    }
    foreach ($monitor in Get-Monitors) {
        $area = $monitor.Bounds
        $name = foreach ($spot in (0.6, 0.3), (0.5, 0.89)) {
            $x, $y = ($area.Left + [int] ($area.Width * $spot[0])), ($area.Top + [int] ($area.Height * $spot[1]))
            $dot = Get-Screen (New-Object System.Drawing.Rectangle $x, $y, 1, 1)
            $actual = $dot.GetPixel(0, 0)
            $dot.Dispose()
            $pictures.Keys | Where-Object {
                $color = [System.Drawing.Color]::FromName($pictures[$_])
                [Math]::Abs($actual.R - $color.R) + [Math]::Abs($actual.G - $color.G) + [Math]::Abs($actual.B - $color.B) -lt 30
            }
        }
        if ($name) { @($name)[0] } else { "$($actual.R),$($actual.G),$($actual.B)" }
    }
}

# Which ones the program believes to be there.
function Get-Told { (Status).monitors | ForEach-Object { "$($_.current)" -replace '^octo__mixed/' } }

# Checks that every monitor soon shows a picture from the right folder, that they are different and
# what the program says, and something else about $seen. Leaves the pictures in $seen.
function Check-Monitors([string] $What, [string[]] $Folders, [scriptblock] $And = { $true }) {
    $isRight = {
        $script:seen = @(Get-Seen)
        $script:told = @(Get-Told)
        # One that is wrong can have the number 0, which PowerShell takes for no.
        $wrong = @(0..($Folders.Count - 1) | Where-Object { $seen[$_] -notlike "$($Folders[$_])/*" })
        $seen.Count -eq $Folders.Count -and $wrong.Count -eq 0 -and "$seen" -eq "$told" -and
            @($seen | Sort-Object -Unique).Count -eq $seen.Count -and (& $And)
    }
    $ok = Wait-Until $isRight 15
    if (-not $ok) { Save-Monitors "$Output\$($What -replace '\W+', '-').png" }
    Check $What $ok "$($seen -join ' and ')$(if ("$seen" -ne "$told") { ", but the program says $($told -join ' and ')" })"
}

function Save-Monitors([string] $File) {
    $all = Get-Screen ([System.Windows.Forms.SystemInformation]::VirtualScreen)
    $all.Save($File)
    $all.Dispose()
}

$env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8098'
$servers = foreach ($arguments in '8098', '8096 1') {
    Start-Process python -ArgumentList "`"$PSScriptRoot\mock_github.py`" `"$repositories`" $arguments" -PassThru -WindowStyle Hidden
}

try {
    Complete-Welcome
    wallpaper add octo/mixed | Out-Null
    wallpaper start | Out-Null
    wallpaper set wide/red.png | Out-Null
    Clear-Desktop
    Check-Monitors 'With one monitor, everything is as usual' 'wide'

    $kind = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'ARM64' } else { 'x64' }
    $Driver = (Resolve-Path "$Driver\$kind").Path
    foreach ($store in 'Root', 'TrustedPublisher') { Import-Certificate "$Driver\IddSampleDriver.cer" -CertStoreLocation "Cert:\LocalMachine\$store" | Out-Null }
    pnputil /add-driver "$Driver\IddSampleDriver.inf" /install | Out-Null

    # Plugged in, and turned
    $before = $seen
    Connect-Monitor
    Check-Monitors 'A monitor that is plugged in gets a wallpaper of its own' 'wide', 'wide' { $seen[0] -eq $before[0] }
    Note ("That took {0:n1} s" -f $plugged.Elapsed.TotalSeconds)
    Set-Monitor -Upright
    Check-Monitors 'A monitor that is turned gets one that suits it' 'wide', 'tall' { $seen[0] -eq $before[0] }
    Save-Monitors "$Output\upright.png"
    wallpaper status | ForEach-Object { Note $_ }

    # Changes
    $scenes = @(, $seen)
    foreach ($number in 1..4) {
        $before = $seen
        wallpaper next | Out-Null
        Check-Monitors "Next changes both ($number)" 'wide', 'tall' { $seen[0] -ne $before[0] -and $seen[1] -ne $before[1] }
        $scenes += , $seen
    }
    wallpaper previous | Out-Null
    Check-Monitors 'Previous goes back on both' 'wide', 'tall' { "$seen" -eq "$($scenes[3])" }
    $before = $seen
    $tray = Tray
    $cpu = $tray.TotalProcessorTime.TotalMilliseconds
    (Get-Content "$data\state.json" -Raw) -replace '"changed": \d+', '"changed": 1000' | Set-Content "$data\state.json" -Encoding Ascii
    [Ui]::WakeUp([Ui]::Window('WallpaperManagerTray'))
    Check-Monitors 'A change that is due is made on both' 'wide', 'tall' { $seen[0] -ne $before[0] -and $seen[1] -ne $before[1] }
    $tray.Refresh()
    $used = $tray.TotalProcessorTime.TotalMilliseconds - $cpu
    $private = $tray.PrivateMemorySize64 / 1MB
    Check 'That takes little CPU time and memory' ($used -lt 500 -and $private -lt 25) ('{0:n0} ms, {1:n1} MB private' -f $used, $private)

    # A particular wallpaper
    $before = $seen
    $other = $pictures.Keys | Where-Object { $_ -like 'tall/*' -and $_ -notin $before } | Select-Object -First 1
    wallpaper set $other | Out-Null
    Check-Monitors 'A wallpaper that is picked goes where it suits' 'wide', 'tall' { $seen[0] -eq $before[0] -and $seen[1] -eq $other }
    $other = $pictures.Keys | Where-Object { $_ -like 'wide/*' -and $_ -notin $before } | Select-Object -First 1
    $answer = wallpaper set $other on 2
    Check-Monitors 'Or to the monitor that is named' 'wide', 'wide' { $seen[0] -eq $before[0] -and $seen[1] -eq $other }
    Note ($answer -join ' ')

    # Span, and back
    wallpaper next | Out-Null
    Check-Monitors 'The next change is as usual again' 'wide', 'tall'
    $before = $seen
    wallpaper mode span | Out-Null
    $same = Wait-Until { $script:seen = @(Get-Seen); $seen[0] -eq $before[0] -and $seen[1] -eq $before[0] }
    Check 'Span shows one wallpaper across both' $same "$($seen -join ' and ')"
    wallpaper mode fill | Out-Null
    Check-Monitors 'After Span, both have their own again' 'wide', 'tall' { "$seen" -eq "$before" }

    # Unplugged, and back
    Disconnect-Monitor
    Start-Sleep 3
    Check-Monitors 'Without the second monitor, the first keeps its wallpaper' 'wide' { $seen[0] -eq $before[0] }
    Connect-Monitor
    Check-Monitors 'A monitor that comes back gets back what it had' 'wide', 'tall' { "$seen" -eq "$before" }
    Note ("That took {0:n1} s" -f $plugged.Elapsed.TotalSeconds)
    # As after sleeping. Some versions of Windows then show there what is on the first one.
    Disconnect-Monitor
    Connect-Monitor
    Check-Monitors 'So does one that was off only for a moment' 'wide', 'tall' { "$seen" -eq "$before" }

    # The first download, from a slow server. The tray hears about every picture that arrives.
    wallpaper remove octo/mixed | Out-Null
    $env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8096'
    $download = Start-Process $program 'add octo/mixed' -PassThru -WindowStyle Hidden
    $env:WALLPAPER_GITHUB_SERVER = 'http://127.0.0.1:8098'
    # A monitor may be without a wallpaper of ours for a moment, but it must not have one that is wrong.
    $meanwhile = @(while (-not $download.HasExited) { @(Get-Told) -join ' and ' }) | Select-Object -Unique
    Check 'During the first download, no monitor gets what does not suit it' (-not ($meanwhile -match '^tall|wide\S*$')) "$($meanwhile -join '; ')"
    Check-Monitors 'After it, both have what suits them' 'wide', 'tall'
    $before = $seen

    # On the other side, and turned while the slideshow wasn't running
    Set-Monitor -Upright -Left
    Check-Monitors 'A monitor that is moved to the left keeps its wallpaper' 'tall', 'wide' { $seen[0] -eq $before[1] -and $seen[1] -eq $before[0] }
    wallpaper exit | Out-Null
    Set-Monitor
    Start-Sleep 1
    wallpaper start | Out-Null
    Check-Monitors 'A monitor that was turned before the start gets one that suits it' 'wide', 'wide' { $seen[0] -eq $before[0] }

    # Everything larger, as on most laptops
    $before = $seen
    $second = Get-Monitors | Where-Object { -not $_.Primary }
    $answer = [Display]::Scale($second.DeviceName, 2)
    if ($answer) { throw "Windows doesn't want everything on the second monitor to be larger: $answer" }
    Start-Sleep 3
    Check-Monitors 'A monitor with a scale of 150 % keeps its wallpaper' 'wide', 'wide' { "$seen" -eq "$before" }
    $size = (Status).monitors[1]
    Check 'It still counts with all its pixels' ($size.width -eq 1920 -and $size.height -eq 1080) "$($size.width) x $($size.height)"

    # The window decides about the monitor it is on.
    wallpaper set wide/red.png on 1 | Out-Null
    wallpaper set wide/green.png on 2 | Out-Null
    wallpaper open
    $window = Wait-Window WallpaperManagerWindow
    Wait-Until { [Ui]::Visible() -contains $window -and [Ui]::Rows($window, $ids.Wallpapers) -eq 8 } | Out-Null
    Start-Sleep 1 # It has to find its own place first.
    $small = [Ui]::Area($window, $ids.Show)
    [Ui]::Move($window, $second.Bounds.Left + 100, $second.Bounds.Top + 700)
    $grown = Wait-Until { $script:large = [Ui]::Area($window, $ids.Show); $large[2] -eq 1.5 * $small[2] -and $large[3] -eq 1.5 * $small[3] }
    Check 'The window takes on the scale of the monitor it is moved to' $grown "a button with $($small[2]) x $($small[3]) has $($large[2]) x $($large[3])"
    [Ui]::Press($window, $ids.Wallpapers, $keys.End)
    Start-Sleep -Milliseconds 500
    [Ui]::Click($window, $ids.Show)
    Check-Monitors 'Set as wallpaper is for the monitor with the window' 'wide', 'wide' { "$seen" -eq 'wide/red.png wide/yellow.png' }
    $status = [Ui]::Text($window, $ids.Status)
    Check 'The window tells what is on both' ($status -like 'Now showing wide/red.png (octo/mixed) and wide/yellow.png (octo/mixed)') $status
    Save-Monitors "$Output\window-on-the-second.png"
    [Ui]::Close($window)
}
catch {
    Check 'The test itself' $false "$_ $($_.ScriptStackTrace)"
    try { Save-Monitors "$Output\failure.png" } catch { Write-Host "No screenshot: $_" }
}
finally {
    wallpaper exit | Out-Null
    $servers, $plug | ForEach-Object { $_ } | Where-Object { $_ } | Stop-Process -Force -ErrorAction Ignore
}

exit (Publish-Results 'Two monitors' "$Output\monitors.txt")
