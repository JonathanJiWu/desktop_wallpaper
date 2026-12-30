# Temporary: who has the program's file open after its window was closed, and for how long?
param([Parameter(Mandatory)] [string] $Package)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\wallpaper-manager\tests\desktop.ps1"
Add-Type @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;
using System.Text;

public static class Users {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] struct Info {
        public int Id; public FILETIME Start;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string App;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string Service;
        public int Type, Status, Session, Restartable;
    }
    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)] static extern int RmStartSession(out uint session, int flags, StringBuilder key);
    [DllImport("rstrtmgr.dll")] static extern int RmEndSession(uint session);
    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)] static extern int RmRegisterResources(uint session, uint files, string[] names, uint applications, IntPtr a, uint services, IntPtr b);
    [DllImport("rstrtmgr.dll", CharSet = CharSet.Unicode)] static extern int RmGetList(uint session, out uint needed, ref uint count, [In, Out] Info[] infos, ref uint reasons);

    public static string Of(string file) {
        uint session, needed, count = 20, reasons = 0;
        if (RmStartSession(out session, 0, new StringBuilder(64)) != 0) return "no session";
        try {
            RmRegisterResources(session, 1, new string[] { file }, 0, IntPtr.Zero, 0, IntPtr.Zero);
            Info[] infos = new Info[20];
            int answer = RmGetList(session, out needed, ref count, infos, ref reasons);
            if (answer != 0) return "answer " + answer;
            List<string> names = new List<string>();
            for (int i = 0; i < count; i++) names.Add(infos[i].App + " (" + infos[i].Id + " " + infos[i].Service + ")");
            return string.Join(", ", names.ToArray());
        } finally { RmEndSession(session); }
    }
}
'@

function Test-Free([string] $File) {
    try { [IO.File]::Open($File, 'Open', 'ReadWrite', 'None').Close(); $true } catch { $false }
}

$bytes = [IO.File]::ReadAllBytes((Resolve-Path "$Package\WallpaperManager.exe").Path)
foreach ($pause in 0, 0, 0, 1500, 5000) {
    # Another byte at the end makes it a program that Windows has never seen.
    $folder = (New-Item "$env:LOCALAPPDATA\Explore\$([Guid]::NewGuid())" -ItemType Directory -Force).FullName
    $file = "$folder\WallpaperManager.exe"
    [IO.File]::WriteAllBytes($file, $bytes + [Guid]::NewGuid().ToByteArray())
    Start-Process $file
    $window = Wait-Window WallpaperManagerWindow
    Start-Sleep -Milliseconds $pause
    $process = Get-Process WallpaperManager
    [Ui]::Close($window)
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $gone = $ended = $free = $null
    $holders = New-Object System.Collections.Generic.List[string]
    while ($watch.Elapsed.TotalSeconds -lt 20 -and ($null -eq $free -or $null -eq $ended)) {
        $now = $watch.ElapsedMilliseconds
        if ($null -eq $gone -and [Ui]::Window('WallpaperManagerWindow') -eq 0) { $gone = $now }
        if ($null -eq $ended -and $process.HasExited) { $ended = $now }
        if (Test-Free $file) { if ($null -eq $free) { $free = $now } }
        else {
            $line = "$([Users]::Of($file)); seen by its name: $([bool] (Get-Process WallpaperManager -ErrorAction Ignore)), path: '$((Get-Process WallpaperManager -ErrorAction Ignore).Path)'"
            if (-not $holders.Count -or $holders[$holders.Count - 1] -notlike "*: $line") { $holders.Add("$now ms: $line") }
        }
    }
    Note "Closed $pause ms after the start: window gone after $gone ms, process ended after $ended ms, file free after $free ms"
    $holders | Select-Object -First 8 | ForEach-Object { Note "   $_" }
}
exit (Publish-Results 'Explore')
