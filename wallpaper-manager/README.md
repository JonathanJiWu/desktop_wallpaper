# Wallpaper Manager

Turns public GitHub repositories into a desktop slideshow for Windows 11. Browse what they have, across the whole screen
if you like, and add a repository as a whole, or pick single wallpapers for a collection of your own, on this PC and in
your own repository on GitHub. The wallpaper then changes every 30 minutes, in Fill mode, until you say otherwise. If
you have several monitors, each one gets its own.

It is a small native program: 1.7 MB on disk, about 2 MB of memory and no processor time while it waits. Nothing else
to install, no administrator rights, no service.

![The window with a collection of 102 wallpapers](../.github/wallpaper-manager.jpg)

## Install

Open **Command Prompt** or **PowerShell** and paste this line:

```bat
cmd /c "cd /d %TEMP% & mkdir WallpaperManager 2>nul & cd WallpaperManager && curl -fLO https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest/download/WallpaperManager-windows-x64.zip && tar -xf WallpaperManager-windows-x64.zip && .\install.cmd"
```

It downloads [the latest release](https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest), unpacks it in your
temporary folder and starts the installer. The same line updates an older version; your collections, wallpapers and
settings stay.

Without the command line:

1. Download `WallpaperManager-windows-x64.zip` from
   [the latest release](https://github.com/JonathanJiWu/desktop_wallpaper/releases/latest).
2. Unpack the whole zip file and double-click **install.cmd**. The programs aren't signed, so Windows may warn you the
   first time: choose **More info > Run anyway**.

The installer needs no administrator rights. It copies the programs to `%LOCALAPPDATA%\Programs\WallpaperManager`, adds
a Start menu shortcut, makes the `wallpaper` command available in new terminal windows, and asks whether to start the
slideshow when you sign in. To do all that without questions, replace `.\install.cmd` at the end of the line with this:

```bat
.\install.cmd -Quiet -Startup On
```

To remove the program, use **Settings > Apps > Installed apps**.

You can also skip the installation and just run `WallpaperManager.exe` from any folder, or
[build it yourself](#build-it-yourself).

## Use the window

| Area | What you can do |
| --- | --- |
| Collections | **Add** opens the window for [browsing](#browse-and-pick). Untick a collection to leave it out of the slideshow. **Refresh** gets new images; **Remove** deletes the collection and its files. |
| Wallpapers | What has been downloaded. Double-click an image to put it on the desktop, on the monitor that the window is on if it suits that one. **Full size** shows it across the whole screen. |
| Slideshow | Pause, resume, go back and forth, and choose how often the wallpaper changes. |
| Display | Fill, Fit, Stretch, Center, Tile or Span. |
| Settings | Start with Windows, how much to download per collection, where to keep it, and [your own repository](#your-own-repository). |

Closing the window doesn't stop the slideshow. It is run by the icon next to the clock, whose menu has the most
important controls. Windows 11 may hide the icon behind the **^** arrow; drag it out to keep it in view. A download
that is under way when you close the window finishes in the background.

### Browse and pick

![Browsing a repository, with three wallpapers selected](../.github/browse.jpg)

**Add** opens a large window, which **F11** makes cover the whole screen. Choose a repository on the left, paste a link,
or type words to search for. Then there are three things you can do:

- **Pick single wallpapers.** Click the ones you like. Shift+click selects a range, Ctrl+A all of them, and the space
  bar works, too. **Add selected** puts them into your repository on GitHub and on this PC, or into only one of the two
  if you say so next to the button. The window stays open, so you can go on.
- **Look at one in full size.** Double-click it. The arrow keys show the next one, a click shows its actual pixels, the
  space bar selects it, and Esc leads back.
- **Add the whole repository.** It becomes a collection that **Refresh** keeps up to date.

On this PC, single wallpapers are in the collection **My wallpapers**. If you have added your own repository as a
collection, and it is within the size limit, those that also go to GitHub are there instead, so that you don't see them
twice.

### Your own repository

GitHub lets nobody change a repository without a key. So the first time you add a wallpaper to yours, the program asks
which one it is and for such a key. **Get a key from GitHub** opens the page where you create it, already filled in:
only choose your repository under **Repository access**, click **Generate token**, and copy the key.

- **What the key can do:** change files in the repository you choose there, for a year. With it, GitHub also answers
  5,000 requests an hour instead of 60.
- **Where it is:** in Windows' Credential Manager, like a password. It is only ever sent to GitHub. **My repository** in
  the settings takes a new key or forgets the old one, and uninstalling the program removes it. To make a key useless,
  delete it [on GitHub](https://github.com/settings/personal-access-tokens).
- **What happens there:** what you add together is one commit, or a few if it is more than 100 MB, and says where each
  wallpaper comes from. It goes into the folder that has most of your wallpapers, unless your link names another one.
  What the repository has already isn't added again. GitHub takes about 80 new files a minute; after that, it wants a
  short break, and the program waits for it.

Everyone can see what is in a public repository, so add only wallpapers that you may share.

## Use PowerShell or Windows Terminal

```powershell
wallpaper add https://github.com/tokyo-night/wallpapers
wallpaper start
```

A link to a folder works too, and downloads only that folder. To look for repositories, use `wallpaper search`:

```powershell
wallpaper add https://github.com/owner/repository/tree/main/landscapes
wallpaper search gruvbox
```

For a single wallpaper, use the link of its page on GitHub:

```powershell
wallpaper pick https://github.com/owner/repository/blob/main/forest.jpg to pc
```

| Command | |
| --- | --- |
| `wallpaper add <link>` | Add a repository, or one folder of it, and download it |
| `wallpaper pick <link> [to <place>]` | Add a single wallpaper to `pc`, to `repository` or to `both` |
| `wallpaper refresh [collection]` | Get what is new in one collection, or in all of them |
| `wallpaper remove <collection>` | Remove a collection and its downloaded wallpapers |
| `wallpaper list [collection]` | List the collections, or the wallpapers in one of them |
| `wallpaper search [words]` | Find public wallpaper repositories on GitHub |
| `wallpaper enable <collection>` | Use a collection in the slideshow |
| `wallpaper disable <collection>` | Leave a collection out of the slideshow |
| `wallpaper start` | Start the slideshow |
| `wallpaper stop` | Pause the slideshow |
| `wallpaper next` | Change to the next wallpaper now |
| `wallpaper previous` | Go back to the previous wallpaper |
| `wallpaper set <file> [on <monitor>]` | Show one particular wallpaper, for example `on 2` |
| `wallpaper interval [time]` | Change every `10m`, `2h` or `1d` |
| `wallpaper mode [mode]` | `fill`, `fit`, `stretch`, `center`, `tile` or `span` |
| `wallpaper status` | Show what is going on |
| `wallpaper startup [on\|off]` | Start the slideshow when you sign in to Windows |
| `wallpaper folder [path]` | Where to keep the wallpapers; moves the ones you have |
| `wallpaper limit [size\|none]` | Most to download per collection, such as `500MB` or `5GB` |
| `wallpaper repository [link\|none]` | Your own repository on GitHub, for wallpapers you pick |
| `wallpaper open` | Open the window |
| `wallpaper exit` | Close the tray icon; the slideshow rests until you start it |

A collection can be given by its number in the list, its name, or part of its name. Monitors are counted from the
left; `wallpaper status` lists them, and without `on`, a wallpaper goes to one that it suits. Without a place, `pick`
does what you have chosen in the window for browsing, which is `both` at first. Without a value,
`interval`, `mode`, `startup`, `folder`, `limit` and `repository` show the current one. `wallpaper help` prints this
list.

Commands return 0 if they worked, 1 if something went wrong and 2 if the command itself was wrong. `list`, `search`
and `status` can answer in JSON:

```powershell
# The wallpapers of the first collection that are larger than 5 MB
$wallpapers = wallpaper list 1 --json | ConvertFrom-Json
$wallpapers | Where-Object bytes -gt 5MB

# Put one of them on the desktop
wallpaper set ($wallpapers | Get-Random).file
```

## Good to know

- **Only images are downloaded.** One request to GitHub returns the list of files; then the JPG, PNG, BMP and WebP
  images are fetched one by one, wherever in the repository they are. Folders whose names start with a dot are
  skipped, because that is where projects keep banners and screenshots. Identical images are stored once, and files
  that only pretend to be images are skipped.
- **A refresh mirrors the repository.** It downloads what is new or changed and deletes what is gone. Your own files
  in a collection's folder become part of the slideshow. They are never deleted, and neither are images you have
  edited.
- **Each collection may take up to 2 GB.** From larger repositories you get a random selection that stays the same
  from one refresh to the next. Change this with `wallpaper limit` or in the window.
- **Each monitor has its own wallpaper.** Upright monitors get upright pictures and wide ones get wide pictures, as
  long as your collections have at least one. If at least ten of those are large enough for the monitor, it gets only
  these. A monitor that you plug in or turn gets a wallpaper that suits it after a few seconds. Span shows one picture
  across all monitors.
- **No repeats.** Every wallpaper of the enabled collections is shown once, in random order, before any is shown
  again, and never on two monitors at a time. Only a monitor for which there are few suitable wallpapers shows those
  more often.
- **Browsing loads the pictures you can see** in full size, a few megabytes each, because GitHub has no smaller ones.
  Nothing is saved until you add something.
- **No connection needed** once the wallpapers are there. The slideshow never goes online.
- **It keeps time.** If the computer was off or asleep when a change was due, it happens when you are back.

## Settings and files

Everything is in `%LOCALAPPDATA%\WallpaperManager`. That isn't in a folder that OneDrive uploads.

| File | |
| --- | --- |
| `settings.json` | Your settings and collections. You can edit it; a mistake is reported and nothing is overwritten. |
| `state.json` | The current wallpapers, the latest ones, and which have had their turn |
| `sizes.json` | How large the images are, if you have several monitors. It can be deleted at any time. |
| `Wallpapers\` | One folder per collection, unless you chose another place |

```json
{
  "slideshow": true,
  "interval_minutes": 30,
  "mode": "fill",
  "limit_mb": 2048,
  "folder": null,
  "repository": "https://github.com/you/wallpapers",
  "add_to": "both",
  "collections": [
    { "source": "https://github.com/owner/repository", "dir": "owner__repository", "enabled": true, "total": 120 }
  ]
}
```

If you change `folder` here, write every backslash twice: `"D:\\Wallpapers"`. `wallpaper folder D:\Wallpapers` is
easier, and it moves the files, too.

GitHub allows 60 requests an hour without an account. Looking at a repository takes one, and so does refreshing a
collection; the pictures themselves don't count. The key for [your own repository](#your-own-repository) raises that to
5,000. A script can put another one in the environment variable `WALLPAPER_GITHUB_TOKEN`. A key that can read a private
repository also makes that repository available as a collection.

## Limitations

- With one monitor, or with Span, the shape and size of the pictures doesn't matter; Fill crops them to fit.
- Monitors that show the same picture (**Duplicate these displays**) count as one.
- The lock screen isn't changed, and animated images don't move.
- Only github.com is supported.
- WebP images need a version of Windows that accepts them as wallpaper. Windows 11 25H2 does. Some older ones refuse,
  and the slideshow skips them.
- Windows Spotlight and Windows' own slideshow end when Wallpaper Manager shows its first wallpaper. That is so in
  Windows 11 25H2. If an older version keeps changing the wallpaper itself, choose **Picture** in **Settings >
  Personalization > Background**.
- If you use several virtual desktops, only the one you are looking at gets the new wallpaper. The others keep theirs
  until a change is due while you are there.
- Windows' Smart App Control, where it is on, doesn't let unsigned programs run at all.
- The windows are light even if Windows is set to dark, but they follow contrast themes.
- GitHub takes no files of more than 100 MB.

## Resource use

Measured by the scripts in `tests` on Windows Server 2025, which has the same core and desktop as Windows 11 24H2:

| | |
| --- | --- |
| Program files | 1.7 MB |
| Tray icon, waiting for the next change | 2.0 to 2.2 MB of private memory, 0 ms of processor time in 45 s |
| One change of wallpaper | 16 to 47 ms of processor time, on one monitor or two |
| Window | About 10 MB, given back when it is closed |
| Browsing this repository, with 16 large pictures in view | Up to 160 MB while they are loading, then 46 MB, or 67 MB with one in full size |

The memory for browsing is given back when that window is closed. On Windows 11 for ARM processors, Windows has to
translate the programs. The tray icon then takes 12 to 14 MB and the window 26 MB, and browsing about 20 MB more than
above. Half an hour of slideshow with one change of wallpaper takes less than 0.2 s of processor time there.

## Build it yourself

You need [Rust](https://rustup.rs) 1.89 or later. In this folder:

```powershell
cargo build --release
powershell -ExecutionPolicy Bypass -File install.ps1
```

`cargo test` runs the unit tests, on Linux and macOS too, because only `src/win` and `src/bin` depend on Windows.
`tests/e2e.ps1` tries out everything on a real desktop, and `tests/monitors.ps1` does so with a second monitor that is
plugged in, turned and unplugged. `tests/readme.ps1` installs the latest release with the line at the top of this page.
[The workflow](../.github/workflows/wallpaper-manager.yml) runs them on Windows 11 after every change.

To publish a new version, raise `version` in `Cargo.toml`, describe it in `CHANGELOG.md`, and merge that into `main`.
When it has passed all tests there, the workflow releases it.

| | |
| --- | --- |
| `src/app.rs` | Everything the app can do; the command line, the tray icon and the window all use it |
| `src/github.rs`, `src/sync.rs` | Listing repositories and downloading images |
| `src/preview.rs` | What a repository has, before it is added |
| `src/own.rs`, `src/upload.rs` | Picking single wallpapers, and adding them to the user's repository |
| `src/rotation.rs` | The order of the slideshow |
| `src/monitor.rs`, `src/picture.rs` | Which images suit which monitor |
| `src/desktop.rs` | What is on the monitors, and how it changes |
| `src/store.rs` | Settings, shared safely between processes |
| `src/win` | Downloads (WinHTTP), wallpaper (IDesktopWallpaper), startup, the key (Credential Manager) |
| `src/bin/wallpaper.rs` | The `wallpaper` command |
| `src/bin/WallpaperManager` | The tray icon, which runs the slideshow, and the windows |
