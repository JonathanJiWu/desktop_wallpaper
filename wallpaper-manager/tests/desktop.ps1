# What the tests have in common: results, pictures, and ways to look at the desktop and to operate
# the window.

Add-Type -AssemblyName System.Drawing, System.Windows.Forms

$results = New-Object System.Collections.Generic.List[string]

function Check([string] $What, $Ok, [string] $Detail) {
    $line = "$(if ($Ok) { 'PASS' } else { 'FAIL' })  $What$(if ($Detail) { "  [$Detail]" })"
    Write-Host $line
    $results.Add($line)
}

function Note([string] $Text) { Write-Host $Text; $results.Add("      $Text") }

# Saves the results, shows them on the page of the workflow run, and returns how many are bad.
function Publish-Results([string] $Title, [string] $File) {
    $failed = @($results | Where-Object { $_ -like 'FAIL*' }).Count
    $lines = @($results) + "$($results.Count - $failed) lines without problems, $failed failures"
    if ($File) { $lines | Set-Content $File -Encoding UTF8 }
    if ($env:GITHUB_ACTIONS) {
        # The page cuts off long texts.
        $part = ''
        foreach ($line in $lines) {
            if (($part + $line).Length -gt 3500) { Write-Host "::notice title=$Title::$part"; $part = '' }
            $part += "$line%0A"
        }
        Write-Host "::notice title=$Title::$part"
    }
    Write-Host $lines[-1]
    $failed
}

# GitHub's machine with Windows 11 opens a terminal with wsl now and then, in front of everything else.
# So let Windows start something in its place that has no window and ends at once.
if ($env:GITHUB_ACTIONS) {
    $wsl = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\wsl.exe'
    New-Item $wsl -Force | New-ItemProperty -Name Debugger -Value systray.exe -Force | Out-Null
    Get-Process wsl -ErrorAction Ignore | Stop-Process -Force
}

function New-Picture([string] $Path, [string] $Color, [int] $Width = 1600, [int] $Height = 900) {
    New-Item (Split-Path $Path) -ItemType Directory -Force | Out-Null
    $bitmap = New-Object System.Drawing.Bitmap $Width, $Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.Clear([System.Drawing.Color]::FromName($Color))
    $format = @{ '.png' = 'Png'; '.jpg' = 'Jpeg'; '.bmp' = 'Bmp' }[[IO.Path]::GetExtension($Path)]
    $bitmap.Save($Path, [System.Drawing.Imaging.ImageFormat]::$format)
    $graphics.Dispose(); $bitmap.Dispose()
}

# The names of the parameters are visible to the script block, so they must not hide its own.
function Wait-Until([scriptblock] $WaitFor, [double] $Seconds = 10) {
    $waitEnd = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $waitEnd) { if (& $WaitFor) { return $true }; Start-Sleep -Milliseconds 100 }
    return [bool] (& $WaitFor)
}

function Get-Screen([System.Drawing.Rectangle] $Area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds) {
    $bitmap = New-Object System.Drawing.Bitmap $area.Width, $area.Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $graphics.Dispose()
    $bitmap
}

function Save-Screen([string] $File) { $screen = Get-Screen; $screen.Save($File); $screen.Dispose() }

# The numbers of the controls in src/bin/WallpaperManager.
$ids = @{
    Collections = 101; Add = 102; Refresh = 103; Remove = 104; WallpapersHeading = 110; Wallpapers = 111; Show = 112; View = 113
    Toggle = 122; Next = 124; Interval = 126; NextChange = 127; Mode = 131; Startup = 141; Repository = 146; RepositoryName = 147; Status = 150
    # The window for browsing
    Link = 201; Results = 204; Summary = 206; About = 207; Previews = 208; FullScreen = 209; To = 212; AddChosen = 213; Said = 214
    # One wallpaper across the whole screen
    Onwards = 301; Caption = 302; Act = 303; Zoom = 304
    # The user's own repository
    OwnLink = 402; Key = 404; Problem = 407
    Ok = 1; Cancel = 2; Yes = 6
}
$keys = @{
    Tab = 0x09; Enter = 0x0D; Ctrl = 0x11; Alt = 0x12; Escape = 0x1B; Space = 0x20; End = 0x23; Home = 0x24
    Up = 0x26; Right = 0x27; Down = 0x28; A = 0x41; T = 0x54; F11 = 0x7A
}

Add-Type @'
using System;
using System.Collections.Generic;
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
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int size);

    // The top-level window that can be seen at a place on the screen, and what it is.
    public static IntPtr At(int x, int y) { return GetAncestor(WindowFromPoint(new Point { X = x, Y = y }), 2); }
    public static string Name(IntPtr window) {
        StringBuilder name = new StringBuilder(200), title = new StringBuilder(200);
        GetClassName(window, name, name.Capacity);
        GetWindowText(window, title, title.Capacity);
        return name + " '" + title + "'";
    }

    delegate bool Visit(IntPtr window, IntPtr extra);
    [DllImport("user32.dll")] static extern bool EnumWindows(Visit visit, IntPtr extra);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    public static IntPtr[] Visible() {
        List<IntPtr> windows = new List<IntPtr>();
        EnumWindows((window, extra) => { if (IsWindowVisible(window)) windows.Add(window); return true; }, IntPtr.Zero);
        return windows.ToArray();
    }
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    public static string InFront { get { return Name(GetForegroundWindow()); } }
    public static bool IsDesktop(IntPtr window) { return Name(window).StartsWith("Progman") || Name(window).StartsWith("WorkerW"); }
    public static void Minimize(IntPtr window) { ShowWindow(window, 6); }
    public static void Maximize(IntPtr window) { ShowWindow(window, 3); }
    public static void Restore(IntPtr window) { ShowWindow(window, 9); }
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    public static void Move(IntPtr window, int x, int y) { SetWindowPos(window, IntPtr.Zero, x, y, 0, 0, 0x15); }
    // What Windows sends when a person wakes the computer: two messages in quick succession.
    [DllImport("user32.dll")] static extern bool SendNotifyMessage(IntPtr window, uint message, IntPtr a, IntPtr b);
    public static void WakeUp(IntPtr window) {
        SendNotifyMessage(window, 0x218, (IntPtr) 0x12, IntPtr.Zero);
        SendNotifyMessage(window, 0x218, (IntPtr) 0x7, IntPtr.Zero);
    }
    [DllImport("user32.dll")] static extern IntPtr SendMessageTimeout(IntPtr window, uint message, IntPtr a, IntPtr b, uint flags, uint milliseconds, out IntPtr result);
    public static bool Responds(IntPtr window) { IntPtr result; return SendMessageTimeout(window, 0, IntPtr.Zero, IntPtr.Zero, 0, 5000, out result) != IntPtr.Zero; }

    // The middle of the window's icon next to the clock. Null if the taskbar has none.
    [StructLayout(LayoutKind.Sequential)] struct Icon { public int Size; public IntPtr Window; public int Number; public Guid Item; }
    [StructLayout(LayoutKind.Sequential)] struct Place { public int Left, Top, Right, Bottom; }
    [DllImport("shell32.dll")] static extern int Shell_NotifyIconGetRect(ref Icon icon, out Place place);
    public static int[] IconPlace(IntPtr window) {
        Icon icon = new Icon { Size = Marshal.SizeOf(typeof(Icon)), Window = window, Number = 1 };
        Place place;
        if (Shell_NotifyIconGetRect(ref icon, out place) < 0) return null;
        return new int[] { (place.Left + place.Right) / 2, (place.Top + place.Bottom) / 2 };
    }

    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint what, uint x, uint y, uint data, UIntPtr extra);
    public static void Mouse(int x, int y, bool right) {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(300);
        mouse_event(right ? 8u : 2u, 0, 0, 0, UIntPtr.Zero);
        System.Threading.Thread.Sleep(80);
        mouse_event(right ? 16u : 4u, 0, 0, 0, UIntPtr.Zero);
    }
    public static void DoubleClick(int x, int y) {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(300);
        for (int time = 0; time < 2; time++) {
            mouse_event(2, 0, 0, 0, UIntPtr.Zero);
            mouse_event(4, 0, 0, 0, UIntPtr.Zero);
            System.Threading.Thread.Sleep(80);
        }
    }

    // A new computer greets its user with a few pages. Until then there is no taskbar.
    public static bool IsNew() { return FindWindow("Shell_OOBEProxy", null) != IntPtr.Zero; }

    // What a screen reader calls a control, or one of the things in it.
    [ComImport, Guid("618736E0-3C3D-11CF-810C-00AA00389B71"), InterfaceType(ComInterfaceType.InterfaceIsDual)]
    interface IAccessible {
        [return: MarshalAs(UnmanagedType.IDispatch)] object get_accParent();
        int get_accChildCount();
        [return: MarshalAs(UnmanagedType.IDispatch)] object get_accChild([MarshalAs(UnmanagedType.Struct)] object child);
        [return: MarshalAs(UnmanagedType.BStr)] string get_accName([MarshalAs(UnmanagedType.Struct)] object child);
    }
    [DllImport("oleacc.dll", PreserveSig = false)]
    static extern void AccessibleObjectFromWindow(IntPtr window, uint part, ref Guid type, [MarshalAs(UnmanagedType.Interface)] out IAccessible control);
    public static string SpokenName(IntPtr window, int id) { return SpokenName(window, id, 0); }
    public static string SpokenName(IntPtr window, int id, int part) {
        Guid type = typeof(IAccessible).GUID;
        IAccessible control;
        AccessibleObjectFromWindow(GetDlgItem(window, id), 0xFFFFFFFC, ref type, out control);
        return control.get_accName(part);
    }

    public static void Close(IntPtr window) { PostMessage(window, 0x10, IntPtr.Zero, IntPtr.Zero); }

    public static IntPtr Window(string windowClass) { return FindWindow(windowClass, null); }
    public static IntPtr Dialog(string title) { return FindWindow("#32770", title); }
    public static void Click(IntPtr window, int id) { PostMessage(GetDlgItem(window, id), 0xF5, IntPtr.Zero, IntPtr.Zero); }
    public static void Type(IntPtr window, int id, string text) { SendMessage(GetDlgItem(window, id), 0xC, IntPtr.Zero, text); }
    public static void Press(IntPtr window, int id, int key) { PostMessage(GetDlgItem(window, id), 0x100, (IntPtr) key, IntPtr.Zero); }
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr window, out Place place);
    public static bool IsVisible(IntPtr window, int id) { return IsWindowVisible(GetDlgItem(window, id)); }
    // Left, top, width and height of a window or, with an id, of a control in it.
    public static int[] Area(IntPtr window) { return Area(window, 0); }
    public static int[] Area(IntPtr window, int id) {
        Place place;
        GetWindowRect(id == 0 ? window : GetDlgItem(window, id), out place);
        return new int[] { place.Left, place.Top, place.Right - place.Left, place.Bottom - place.Top };
    }
    public static int Rows(IntPtr window, int id) { return (int) SendMessage(GetDlgItem(window, id), 0x1004, IntPtr.Zero, IntPtr.Zero); }
    public static string Text(IntPtr window, int id) {
        StringBuilder text = new StringBuilder(1000);
        SendMessage(GetDlgItem(window, id), 0xD, (IntPtr) text.Capacity, text);
        return text.ToString();
    }
}
'@
# Where a color is in a control or, for 0, in a window: the middle of it on the screen, and how much of
# the area it takes up.
function Find-Color([IntPtr] $Window, [int] $Control, [string] $Name) {
    $color = [System.Drawing.Color]::FromName($Name)
    $left, $top, $width, $height = [Ui]::Area($Window, $Control)
    $picture = Get-Screen (New-Object System.Drawing.Rectangle $left, $top, $width, $height)
    $step = [Math]::Max(5, [int] [Math]::Sqrt($width * $height / 8000))
    $all = $found = $sumX = $sumY = 0
    for ($x = 2; $x -lt $width; $x += $step) {
        for ($y = 2; $y -lt $height; $y += $step) {
            $all++
            $pixel = $picture.GetPixel($x, $y)
            if ([Math]::Abs($pixel.R - $color.R) + [Math]::Abs($pixel.G - $color.G) + [Math]::Abs($pixel.B - $color.B) -lt 30) {
                $found++; $sumX += $x; $sumY += $y
            }
        }
    }
    $picture.Dispose()
    $count = [Math]::Max(1, $found)
    [pscustomobject] @{ Share = $found / $all; X = [int] ($left + $sumX / $count); Y = [int] ($top + $sumY / $count) }
}

# Which of these colors take up some space, each at least a hundredth of it.
function Find-Colors([IntPtr] $Window, [int] $Control, [string[]] $Colors) {
    $Colors | Where-Object { (Find-Color $Window $Control $_).Share -gt 0.01 }
}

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

# From left to right. .NET remembers the monitors of the beginning unless it is made to look again.
function Get-Monitors {
    [System.Windows.Forms.Screen].GetField('screens', 'NonPublic, Static').SetValue($null, $null)
    [System.Windows.Forms.Screen]::AllScreens | Sort-Object { $_.Bounds.Left }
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

# Clicks on the title bar of a window, so that the keys are for it.
function Enter-Window([IntPtr] $Window) {
    $left, $top, $width, $null = [Ui]::Area($Window)
    [Ui]::Mouse($left + $width / 3, $top + 12, $false)
    Start-Sleep -Milliseconds 700 # Two clicks in a row would count as a double-click.
}

# Clicks through the pages that greet the user of a new computer, as a person would.
function Complete-Welcome {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    for ($page = 0; $page -lt 8 -and [Ui]::IsNew(); $page++) {
        # Next and Accept are in the same place.
        [Ui]::Mouse([int] ($area.Width * 0.847), [int] ($area.Height * 0.854), $false)
        Start-Sleep 4
    }
    if ($page) {
        Press-Keys 0x1B # Escape, because the Start menu opens afterwards.
        Note "$page pages to welcome the user, completed: $(-not [Ui]::IsNew())"
    }
}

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

# Whether the desktop has a color at a place given in fractions of the screen, or -Not.
function Test-Desktop([string] $Color, [double] $X = 0.5, [double] $Y = 0.5, [double] $Seconds = 10, [switch] $Not) {
    $expected = [System.Drawing.Color]::FromName($Color)
    $looksRight = {
        $screen = Get-Screen
        $actual = $screen.GetPixel([int] ($screen.Width * $X), [int] ($screen.Height * $Y))
        $screen.Dispose()
        $script:seen = "$($actual.R),$($actual.G),$($actual.B)"
        $difference = [Math]::Abs($actual.R - $expected.R) + [Math]::Abs($actual.G - $expected.G) + [Math]::Abs($actual.B - $expected.B)
        ($difference -lt 30) -ne $Not
    }
    if (Wait-Until $looksRight $Seconds) { return $true }
    # Another window may have turned up in the meantime.
    Clear-Desktop
    Wait-Until $looksRight 3
}
