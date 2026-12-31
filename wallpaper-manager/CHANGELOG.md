# Versions

The text below a version number becomes the description of its release.

## 0.3.0

Browse on the whole screen, look at wallpapers in full size, and pick the ones you like.

### New

- **A large window for browsing.** **Add** now opens a window that takes most of the screen, with pictures about three times as large as before. Resize it, maximize it, or press F11 for the whole screen.
- **Single wallpapers.** Click the pictures you like and add only those. They go to your own repository on GitHub and to this PC, or to just one of the two if you say so. On this PC, they are in a new collection called **My wallpapers**, or in that of your repository if you have added it.
- **Full size.** Double-click a picture to see it across the whole screen. The arrow keys show the next one, and a click shows its actual pixels. This also works for the wallpapers that you have downloaded already; from there, you can put the one you see on the desktop.
- **Your own repository.** The first time you add a wallpaper to it, the program asks which one it is and helps you to get the key that GitHub wants for that. Windows keeps the key like a password. What you add together becomes one commit, which says where the wallpapers come from.
- **In PowerShell and Terminal:** `wallpaper pick <link> to pc` adds a single wallpaper, and `wallpaper repository <link>` connects your repository.

### Changed

- **Preview** in the main window is now called **Full size** and no longer opens another program.
- With a contrast theme, all pictures have its colors around them. There used to be white bars beside upright ones.
- If you switch to another program and come back, the keyboard is where you left it.
- **Stop** also works while your wallpapers are being moved to another folder.
- Moving your wallpapers no longer mixes them with a folder of the same name that is there already.
- With the key for your repository, GitHub answers 5,000 requests an hour instead of 60.
- Older versions can't read the settings once there is **My wallpapers**. If you go back to one, it says so and changes nothing.

### Install or update

Open **Command Prompt** or **PowerShell** and paste this line:

```bat
cmd /c "cd /d %TEMP% & mkdir WallpaperManager 2>nul & cd WallpaperManager && curl -fLO https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest/download/WallpaperManager-windows-x64.zip && tar -xf WallpaperManager-windows-x64.zip && .\install.cmd"
```

It downloads the latest release, unpacks it and starts the installer. That needs no administrator rights. An older version is replaced; your collections, wallpapers and settings stay.

Or download `WallpaperManager-windows-x64.zip` below, unpack the whole file and double-click `install.cmd`. The programs aren't signed, so Windows may warn you the first time: choose **More info > Run anyway**.

The [README](https://github.com/JonathanJiWu/desktop_wallpaper/blob/v0.3.0/wallpaper-manager/README.md) explains all commands and settings, and lists the limitations.

## 0.2.1

Makes installing and updating more reliable. The program itself works exactly as in 0.2.0.

### Fixed

- The installer asks only once whether to start with Windows. If you installed the program again without having changed a setting in between, it used to ask a second time.
- Updating waits until Windows has let go of the old version's files, and so does uninstalling. Within seconds of the program's very first start, an update could fail because they were still in use.

### Install or update

Open **Command Prompt** or **PowerShell** and paste this line:

```bat
cmd /c "cd /d %TEMP% & mkdir WallpaperManager 2>nul & cd WallpaperManager && curl -fLO https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest/download/WallpaperManager-windows-x64.zip && tar -xf WallpaperManager-windows-x64.zip && .\install.cmd"
```

It downloads the latest release, unpacks it and starts the installer. That needs no administrator rights. An older version is replaced; your collections, wallpapers and settings stay.

Or download `WallpaperManager-windows-x64.zip` below, unpack the whole file and double-click `install.cmd`. The programs aren't signed, so Windows may warn you the first time: choose **More info > Run anyway**.

The [README](https://github.com/JonathanJiWu/desktop_wallpaper/blob/v0.2.1/wallpaper-manager/README.md) explains all commands and settings, and lists the limitations.

## 0.2.0

See what is in a repository before you add it, and give every monitor its own wallpaper.

### New

- **Previews:** select a search result or paste a link in the Add window, and you see how many wallpapers the repository has, how much there is to download, and the pictures themselves. Nothing is saved until you add it.
- **Several monitors:** each one gets a different wallpaper. Upright monitors get upright pictures and wide ones get wide pictures whenever your collections have any, preferably with enough pixels for the monitor. One that you plug in or turn gets a wallpaper that suits it after a few seconds, and one that comes back gets back what it had. Span still shows one picture across all of them.
- **On a particular monitor:** `wallpaper set mountain.jpg on 2` puts a wallpaper on the second monitor from the left, and `wallpaper status` lists what is on each of them. In the window, **Set as wallpaper** is for the monitor that the window is on, or for another one if the picture suits that better.
- Upright pictures are no longer cropped to a wide strip in the window, and photos are shown the way the camera was held.

With one monitor, the slideshow works as before.

### Install or update

1. Download `WallpaperManager-windows-x64.zip` below and unpack the whole file.
2. Double-click `install.cmd`. It needs no administrator rights. An older version is replaced; your collections, wallpapers and settings stay.

The programs aren't signed, so Windows may warn you the first time: choose **More info > Run anyway**.

The [README](https://github.com/JonathanJiWu/desktop_wallpaper/blob/v0.2.0/wallpaper-manager/README.md) explains all commands and settings, and lists the limitations.

## 0.1.0

The first version of Wallpaper Manager, a tiny native Windows 11 program that turns public GitHub repositories into wallpaper collections and changes the wallpaper every 30 minutes.

### Install

1. Download `WallpaperManager-windows-x64.zip` below and unpack the whole file.
2. Double-click `install.cmd`. It needs no administrator rights.

The programs aren't signed, so Windows may warn you the first time: choose **More info > Run anyway**.

### What it can do

- **Collections from GitHub:** add a repository, or one folder of it, by its link, or search GitHub for one. Only images are downloaded, and they stay on your computer.
- **Slideshow:** goes through all enabled collections in random order, without repeats. Pause it, go back and forth, and choose how often the wallpaper changes.
- **Display:** Fill, Fit, Stretch, Center, Tile or Span.
- **Three ways to use it:** a compact window, an icon next to the clock, and the `wallpaper` command for PowerShell and Terminal.
- **Light:** 1.3 MB on disk, and about 2 MB of memory and no processor time while it waits. On ARM processors, it takes about 11 MB of memory.

The [README](https://github.com/JonathanJiWu/desktop_wallpaper/blob/v0.1.0/wallpaper-manager/README.md) explains all commands and settings, and lists the limitations.
