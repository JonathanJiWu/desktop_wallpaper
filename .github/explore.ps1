# Temporary: how often does an update fail because the program's file is still in use?
param([Parameter(Mandatory)] [string] $Package, [Parameter(Mandatory)] [string] $Installer)

$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\..\wallpaper-manager\tests\desktop.ps1"
$Package = (Resolve-Path $Package).Path
if ($Installer -eq 'corrected') { Copy-Item "$PSScriptRoot\explore-install.ps1" "$Package\install.ps1" -Force }
$bytes = [IO.File]::ReadAllBytes("$Package\WallpaperManager.exe")

function Update {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $said = (& powershell -NoProfile -ExecutionPolicy Bypass -File "$Package\install.ps1" -Quiet 2>&1 | ForEach-Object { "$_" }) -join ' '
    $ok = $said -like '*is installed.*'
    "$(if ($ok) { 'worked' } else { 'FAILED' }) in $($watch.ElapsedMilliseconds) ms$(if (-not $ok) { ": $($said.Substring(0, [Math]::Min(160, $said.Length)))" })"
}

Note "First: $(Update)"
# Again at once, with a program that Windows has never seen before
foreach ($pause in 0.3, 0.6, 1, 1.5, 2, 3) {
    [IO.File]::WriteAllBytes("$Package\WallpaperManager.exe", $bytes + [Guid]::NewGuid().ToByteArray())
    Update | Out-Null
    Start-Sleep -Milliseconds ($pause * 1000)
    Note "New program, updated $pause s after its start: $(Update)"
}
# As in real life: it has been running for a while.
foreach ($number in 1..6) {
    Start-Sleep 18
    Note "Running for 18 s ($number): $(Update)"
}
exit 0
