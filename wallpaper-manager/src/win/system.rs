use std::env;
use std::ffi::c_void;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{ptr, slice, thread};

use windows::Win32::Foundation::{E_FAIL, FILETIME, HWND, LPARAM, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
use windows::Win32::Security::Credentials::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::app::System;
use crate::monitor::Monitor;
use crate::picture::Size;
use crate::store::Mode;
use crate::{Error, Result};

/// How the running parts of the app find each other's windows.
pub const TRAY_CLASS: PCWSTR = w!("WallpaperManagerTray");
pub const WINDOW_CLASS: PCWSTR = w!("WallpaperManagerWindow");

/// Sent to those windows when settings or the wallpaper changed.
pub const CHANGED: u32 = WM_APP + 1;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
/// Where Task Manager keeps note of the startup apps the user switched off.
const APPROVED_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
const RUN_VALUE: PCWSTR = w!("WallpaperManager");

pub struct WinSystem;

impl System for WinSystem {
    fn monitors(&self) -> Vec<Monitor> {
        let _com = Com::new();
        // SAFETY: COM is initialised on this thread.
        let mut monitors = unsafe {
            CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL)
                .and_then(|desktop| find_monitors(&desktop))
                .unwrap_or_default()
        };
        monitors.sort_by_key(|monitor| (monitor.left, monitor.top));
        // Monitors that show the same are at the same place and need the same wallpaper.
        monitors.dedup_by_key(|monitor| place_of(monitor));
        monitors
    }

    fn set_wallpaper(&self, image: &Path, mode: Mode, only: Option<&Monitor>) -> Result<()> {
        if !image.is_file() {
            return Err(Error::new(format!("{} no longer exists.", image.display())));
        }
        let _com = Com::new();
        // SAFETY: COM is initialised on this thread and every argument outlives its call.
        let result = unsafe {
            match CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) {
                Ok(desktop) => show(&desktop, image, mode, only),
                Err(_) => show_without_shell(image, mode),
            }
        };
        result.map_err(|error| Error::new(format!("Windows couldn't show {}: {}", image.display(), error.message())))
    }

    fn announce(&self) {
        for class in [TRAY_CLASS, WINDOW_CLASS] {
            if let Some(window) = find_window(class) {
                // SAFETY: a message without pointers; the window may be gone, which is fine.
                let _ = unsafe { PostMessageW(Some(window), CHANGED, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    fn background_running(&self) -> bool {
        find_window(TRAY_CLASS).is_some()
    }

    fn start_background(&self) -> Result<()> {
        launch("--tray")?;
        if wait_until(|| self.background_running()) { Ok(()) } else { Err(Error::new("The tray icon didn't start.")) }
    }

    fn stop_background(&self) {
        if let Some(window) = find_window(TRAY_CLASS) {
            // SAFETY: a message without pointers.
            let _ = unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            wait_until(|| !self.background_running());
        }
    }

    fn starts_with_windows(&self) -> bool {
        let switched_off = read_registry(APPROVED_KEY, RRF_RT_REG_BINARY).is_some_and(|data| data[0] & 1 == 1);
        read_registry(RUN_KEY, RRF_RT_REG_SZ).is_some_and(|data| starts_this_program(&data)) && !switched_off
    }

    fn set_starts_with_windows(&self, on: bool) -> Result<()> {
        // SAFETY: the data pointer and its size in bytes belong together.
        let result = unsafe {
            if on {
                let command = HSTRING::from(startup_command());
                let (data, size) = (command.as_ptr().cast::<c_void>(), (command.len() as u32 + 1) * 2);
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED_KEY, RUN_VALUE);
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(data), size)
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE)
            }
        };
        if result.is_ok() || self.starts_with_windows() == on {
            Ok(())
        } else {
            Err(Error::new("Windows didn't let the startup setting be changed."))
        }
    }

    fn open_window(&self) -> Result<()> {
        launch("")
    }

    fn key(&self) -> Option<String> {
        read_key(KEY_NAME)
    }

    fn set_key(&self, key: Option<&str>) -> Result<()> {
        write_key(KEY_NAME, key)
    }

    fn now(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
    }

    /// `14:32`, or `Fri 14:32` if that isn't today.
    fn time_text(&self, time: u64) -> String {
        let (Some(then), Some(now)) = (local_time(time), local_time(self.now())) else { return String::new() };
        let mut buffer = [0; 80];
        let text = |buffer: &[u16], length: i32| {
            String::from_utf16_lossy(&buffer[..usize::try_from(length).unwrap_or(0).saturating_sub(1)])
        };
        // SAFETY: the buffers know their sizes, and the results count the final zero.
        unsafe {
            let length =
                GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&then), PCWSTR::null(), Some(&mut buffer));
            let clock = text(&buffer, length);
            if (then.wYear, then.wMonth, then.wDay) == (now.wYear, now.wMonth, now.wDay) {
                return clock;
            }
            let day = w!("ddd");
            let length = GetDateFormatEx(PCWSTR::null(), Default::default(), Some(&then), day, Some(&mut buffer), None);
            format!("{} {clock}", text(&buffer, length))
        }
    }
}

/// What the key is called in the Credential Manager of Windows.
const KEY_NAME: PCWSTR = w!("WallpaperManager:github.com");

fn read_key(name: PCWSTR) -> Option<String> {
    let mut credential = ptr::null_mut();
    // SAFETY: if this works, the credential is ours until it is freed, and it knows its size.
    unsafe {
        CredReadW(name, CRED_TYPE_GENERIC, None, &mut credential).ok()?;
        let CREDENTIALW { CredentialBlob: start, CredentialBlobSize: size, .. } = *credential;
        let key = if start.is_null() { Vec::new() } else { slice::from_raw_parts(start, size as usize).to_vec() };
        CredFree(credential.cast());
        String::from_utf8(key).ok().filter(|key| !key.is_empty())
    }
}

/// None deletes it.
fn write_key(name: PCWSTR, key: Option<&str>) -> Result<()> {
    let Some(key) = key else {
        // SAFETY: plain call. It fails if there is none, which is just as well.
        let _ = unsafe { CredDeleteW(name, CRED_TYPE_GENERIC, None) };
        return Ok(());
    };
    let mut content = key.as_bytes().to_vec();
    let mut user = HSTRING::from("GitHub").to_vec();
    user.push(0);
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.0.cast_mut()),
        CredentialBlobSize: content.len() as u32,
        CredentialBlob: content.as_mut_ptr(),
        // On this PC, for this user.
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: everything the credential points to outlives the call.
    unsafe { CredWriteW(&credential, 0) }
        .map_err(|error| Error::new(format!("Windows couldn't keep the key: {}", error.message())))
}

/// The monitors that are on. Windows also knows some that have been unplugged.
unsafe fn find_monitors(desktop: &IDesktopWallpaper) -> windows::core::Result<Vec<Monitor>> {
    let mut monitors = Vec::new();
    // SAFETY: the caller has initialised COM; every id is a string that is ours to free.
    unsafe {
        for index in 0..desktop.GetMonitorDevicePathCount()? {
            let id = take_string(desktop.GetMonitorDevicePathAt(index)?);
            let Ok(RECT { left, top, right, bottom }) = desktop.GetMonitorRECT(&HSTRING::from(&id)) else { continue };
            let size = Size { width: (right - left).max(0) as u32, height: (bottom - top).max(0) as u32 };
            if size.width > 0 && size.height > 0 {
                let shows = desktop.GetWallpaper(&HSTRING::from(&id)).map(|path| take_string(path));
                monitors.push(Monitor { id, left, top, size, shows: shows.unwrap_or_default().into() });
            }
        }
    }
    Ok(monitors)
}

/// Copies a string that COM has given us and frees it.
///
/// # Safety
/// It must be such a string.
unsafe fn take_string(text: PWSTR) -> String {
    // SAFETY: promised by the caller.
    unsafe {
        let copy = String::from_utf16_lossy(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        copy
    }
}

fn place_of(monitor: &Monitor) -> (i32, i32, u32, u32) {
    (monitor.left, monitor.top, monitor.size.width, monitor.size.height)
}

unsafe fn show(
    desktop: &IDesktopWallpaper,
    image: &Path,
    mode: Mode,
    only: Option<&Monitor>,
) -> windows::core::Result<()> {
    let position = match mode {
        Mode::Fill => DWPOS_FILL,
        Mode::Fit => DWPOS_FIT,
        Mode::Stretch => DWPOS_STRETCH,
        Mode::Center => DWPOS_CENTER,
        Mode::Tile => DWPOS_TILE,
        Mode::Span => DWPOS_SPAN,
    };
    // SAFETY: the caller has initialised COM.
    unsafe {
        if desktop.GetPosition()? != position {
            desktop.SetPosition(position)?;
        }
        let image = HSTRING::from(image.as_os_str());
        let Some(only) = only else { return desktop.SetWallpaper(PCWSTR::null(), &image) };
        let mut result = Err(E_FAIL.into());
        for monitor in find_monitors(desktop)?.iter().filter(|monitor| place_of(monitor) == place_of(only)) {
            result = desktop.SetWallpaper(&HSTRING::from(&monitor.id), &image);
        }
        result
    }
}

/// The older way, for sessions in which the desktop isn't run by Explorer.
unsafe fn show_without_shell(image: &Path, mode: Mode) -> windows::core::Result<()> {
    let (style, tile) = match mode {
        Mode::Fill => (w!("10"), w!("0")),
        Mode::Fit => (w!("6"), w!("0")),
        Mode::Stretch => (w!("2"), w!("0")),
        Mode::Center => (w!("0"), w!("0")),
        Mode::Tile => (w!("0"), w!("1")),
        Mode::Span => (w!("22"), w!("0")),
    };
    let path = HSTRING::from(image.as_os_str());
    // SAFETY: the values are zero-terminated strings of the given sizes.
    unsafe {
        for (name, value) in [(w!("WallpaperStyle"), style), (w!("TileWallpaper"), tile)] {
            let size = (value.len() as u32 + 1) * 2;
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                w!(r"Control Panel\Desktop"),
                name,
                REG_SZ.0,
                Some(value.0.cast()),
                size,
            )
            .ok()?;
        }
        let save = SPIF_UPDATEINIFILE | SPIF_SENDCHANGE;
        SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(path.as_ptr() as *mut c_void), save)
    }
}

/// Keeps COM usable on the current thread.
pub struct Com(bool);

impl Com {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        // SAFETY: undone in `drop` if it succeeded.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful call in `new`.
            unsafe { CoUninitialize() };
        }
    }
}

fn find_window(class: PCWSTR) -> Option<HWND> {
    // SAFETY: the class name is a constant.
    unsafe { FindWindowW(class, PCWSTR::null()) }.ok()
}

/// The program with the tray icon and the window, installed next to this one.
fn program() -> std::path::PathBuf {
    env::current_exe().unwrap_or_default().with_file_name("WallpaperManager.exe")
}

/// What Windows should do when the user signs in.
fn startup_command() -> String {
    format!("\"{}\" --tray", program().display())
}

/// An entry may also be left over from a copy of the program that was somewhere else.
fn starts_this_program(entry: &[u8]) -> bool {
    let units: Vec<_> = entry.as_chunks().0.iter().copied().map(u16::from_ne_bytes).collect();
    // Windows doesn't mind whether a path is written in capitals, and the program can be started
    // either way.
    String::from_utf16_lossy(&units).trim_end_matches('\0').to_lowercase() == startup_command().to_lowercase()
}

/// Starts the program through the shell, so that it doesn't inherit our output. If it did,
/// `wallpaper start | Out-Null` would wait until the tray icon is closed.
fn launch(arguments: &str) -> Result<()> {
    let program = program();
    let _com = Com::new();
    // SAFETY: every string outlives the call.
    let result = unsafe {
        let (file, arguments) = (HSTRING::from(program.as_os_str()), HSTRING::from(arguments));
        ShellExecuteW(None, w!("open"), &file, &arguments, PCWSTR::null(), SW_SHOWNORMAL)
    };
    // Values up to 32 are errors, for historical reasons.
    if result.0 as usize > 32 { Ok(()) } else { Err(Error::new(format!("{} couldn't be started.", program.display()))) }
}

fn wait_until(done: impl Fn() -> bool) -> bool {
    (0..100).any(|_| {
        let done = done();
        if !done {
            thread::sleep(Duration::from_millis(50));
        }
        done
    })
}

/// The app's entry below a key of the current user, if it is there.
fn read_registry(key: PCWSTR, kind: REG_ROUTINE_FLAGS) -> Option<Vec<u8>> {
    let mut data = vec![0; 1024];
    let mut size = data.len() as u32;
    // SAFETY: `size` says how large the buffer is.
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, RUN_VALUE, kind, None, Some(data.as_mut_ptr().cast()), Some(&mut size))
    };
    data.truncate(size as usize);
    (result.is_ok() && !data.is_empty()).then_some(data)
}

fn local_time(time: u64) -> Option<SYSTEMTIME> {
    // Windows counts tenths of microseconds since 1601.
    let ticks = (time + 11_644_473_600) * 10_000_000;
    let file_time = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: plain conversions between structs on the stack.
    unsafe {
        FileTimeToSystemTime(&file_time, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_startup_entry_counts_however_the_path_is_written() {
        let entry = |text: &str| text.encode_utf16().chain([0]).flat_map(u16::to_ne_bytes).collect::<Vec<_>>();
        let command = startup_command();
        for text in [&command, &command.to_uppercase(), &command.to_lowercase()] {
            assert!(starts_this_program(&entry(text)), "{text}");
        }
        assert!(!starts_this_program(&entry(r#""C:\Elsewhere\WallpaperManager.exe" --tray"#)));
        assert!(!starts_this_program(&entry(&command.replace(" --tray", ""))));
    }

    #[test]
    fn a_key_is_kept_and_deleted() {
        const NAME: PCWSTR = w!("WallpaperManager:test");
        write_key(NAME, None).unwrap();
        assert_eq!(read_key(NAME), None);
        for key in ["github_pat_11ABC_xyz", "another"] {
            write_key(NAME, Some(key)).unwrap();
            assert_eq!(read_key(NAME).as_deref(), Some(key));
        }
        write_key(NAME, None).unwrap();
        assert_eq!(read_key(NAME), None);
        write_key(NAME, None).unwrap();
    }

    #[test]
    fn times_of_other_days_mention_the_day() {
        let now = WinSystem.now();
        let (today, next_week) = (WinSystem.time_text(now), WinSystem.time_text(now + 6 * 24 * 3600));
        assert!(today.chars().next().is_some_and(|c| c.is_ascii_digit()) && today.contains(':'), "{today}");
        assert!(next_week.len() > today.len() && next_week.ends_with(&today), "{next_week}");
    }
}
