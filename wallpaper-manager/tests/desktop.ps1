# What the tests need to look at the desktop and to operate the window. Uses a function called Note
# of the script that includes it.

Add-Type -AssemblyName System.Drawing, System.Windows.Forms

# The names of the parameters are visible to the script block, so they must not hide its own.
function Wait-Until([scriptblock] $WaitFor, [double] $Seconds = 10) {
    $waitEnd = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $waitEnd) { if (& $WaitFor) { return $true }; Start-Sleep -Milliseconds 100 }
    return [bool] (& $WaitFor)
}

function Get-Screen {
    $area = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bitmap = New-Object System.Drawing.Bitmap $area.Width, $area.Height
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($area.Location, [System.Drawing.Point]::Empty, $area.Size)
    $graphics.Dispose()
    $bitmap
}

function Save-Screen([string] $File) { $screen = Get-Screen; $screen.Save($File); $screen.Dispose() }

# Operates the controls of a window by their numbers in src/bin/WallpaperManager.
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

    // A new computer greets its user with a few pages. Until then there is no taskbar.
    public static bool IsNew() { return FindWindow("Shell_OOBEProxy", null) != IntPtr.Zero; }

    // What a screen reader calls a control.
    [ComImport, Guid("618736E0-3C3D-11CF-810C-00AA00389B71"), InterfaceType(ComInterfaceType.InterfaceIsDual)]
    interface IAccessible {
        [return: MarshalAs(UnmanagedType.IDispatch)] object get_accParent();
        int get_accChildCount();
        [return: MarshalAs(UnmanagedType.IDispatch)] object get_accChild([MarshalAs(UnmanagedType.Struct)] object child);
        [return: MarshalAs(UnmanagedType.BStr)] string get_accName([MarshalAs(UnmanagedType.Struct)] object child);
    }
    [DllImport("oleacc.dll", PreserveSig = false)]
    static extern void AccessibleObjectFromWindow(IntPtr window, uint part, ref Guid type, [MarshalAs(UnmanagedType.Interface)] out IAccessible control);
    public static string SpokenName(IntPtr window, int id) {
        Guid type = typeof(IAccessible).GUID;
        IAccessible control;
        AccessibleObjectFromWindow(GetDlgItem(window, id), 0xFFFFFFFC, ref type, out control);
        return control.get_accName(0);
    }

    public static void Close(IntPtr window) { PostMessage(window, 0x10, IntPtr.Zero, IntPtr.Zero); }

    public static IntPtr Window(string windowClass) { return FindWindow(windowClass, null); }
    public static IntPtr Dialog(string title) { return FindWindow("#32770", title); }
    public static void Click(IntPtr window, int id) { PostMessage(GetDlgItem(window, id), 0xF5, IntPtr.Zero, IntPtr.Zero); }
    public static void Type(IntPtr window, int id, string text) { SendMessage(GetDlgItem(window, id), 0xC, IntPtr.Zero, text); }
    public static void Press(IntPtr window, int id, int key) { PostMessage(GetDlgItem(window, id), 0x100, (IntPtr) key, IntPtr.Zero); }
    public static int Rows(IntPtr window, int id) { return (int) SendMessage(GetDlgItem(window, id), 0x1004, IntPtr.Zero, IntPtr.Zero); }
    public static string Text(IntPtr window, int id) {
        StringBuilder text = new StringBuilder(1000);
        SendMessage(GetDlgItem(window, id), 0xD, (IntPtr) text.Capacity, text);
        return text.ToString();
    }
}
'@
function Wait-Window([string] $Class) {
    Wait-Until { [Ui]::Window($Class) -ne 0 } | Out-Null
    [Ui]::Window($Class)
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
