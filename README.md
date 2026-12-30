# desktop_wallpaper

- [wallpapers](wallpapers): a collection of wallpapers
- [wallpaper-manager](wallpaper-manager/README.md): Wallpaper Manager, a tiny Windows 11 program that turns GitHub
  repositories like this one into a desktop slideshow

## Install Wallpaper Manager

Open **Command Prompt** or **PowerShell** and paste this line:

```bat
cmd /c "cd /d %TEMP% & mkdir WallpaperManager 2>nul & cd WallpaperManager && curl -fLO https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest/download/WallpaperManager-windows-x64.zip && tar -xf WallpaperManager-windows-x64.zip && .\install.cmd"
```

It downloads and installs [the latest release](https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest). The
same line updates an older version. It needs no administrator rights.
