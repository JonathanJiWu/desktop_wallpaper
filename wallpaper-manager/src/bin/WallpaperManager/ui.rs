//! The little that is needed on top of the Windows API to have windows.

use std::cell::Cell;
use std::ffi::{OsString, c_void};
use std::ops::Range;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::thread;

use wallpaper_manager::win::Com;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, Result, w};

pub const TITLE: PCWSTR = w!("Wallpaper Manager");

/// The number of the icon among the program's resources.
#[allow(clippy::manual_dangling_ptr)]
pub const ICON: PCWSTR = PCWSTR(1 as *const u16);

/// Something that handles the messages of a window.
pub trait Handler {
    /// None leaves the message to Windows.
    ///
    /// This is re-entered whenever a call into Windows sends a message to the same window, so
    /// nothing may stay borrowed across such calls.
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT>;
}

/// Creates a window of its own class without showing it.
pub fn create_window<T: Handler>(
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    owner: Option<HWND>,
) -> Result<HWND> {
    // SAFETY: the class is registered with valid strings and a matching window procedure.
    unsafe {
        let class_info = WNDCLASSW {
            lpfnWndProc: Some(window_procedure::<T>),
            cbWndExtra: size_of::<isize>() as i32, // For `FOCUS`.
            hInstance: instance(),
            hIcon: LoadIconW(Some(instance()), ICON)?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH((COLOR_3DFACE.0 as usize + 1) as *mut c_void),
            lpszClassName: class,
            ..Default::default()
        };
        // Fails harmlessly if the class exists because the window was opened before.
        RegisterClassW(&class_info);
        let size = CW_USEDEFAULT;
        CreateWindowExW(
            Default::default(),
            class,
            title,
            style,
            size,
            size,
            size,
            size,
            owner,
            None,
            Some(instance()),
            None,
        )
    }
}

/// Sends the messages of a window to `handler`, which must live until the window is destroyed.
pub fn set_handler<T: Handler>(window: HWND, handler: &T) {
    // SAFETY: only stores the address.
    unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, handler as *const T as isize) };
}

/// Where a window keeps the control that had the keyboard before another window came to the front.
const FOCUS: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);

unsafe extern "system" fn window_procedure<T: Handler>(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the pointer is null or was set by `set_handler`, whose caller keeps it alive.
    unsafe {
        let handler = GetWindowLongPtrW(window, GWLP_USERDATA) as *const T;
        match message {
            WM_NCDESTROY => _ = SetWindowLongPtrW(window, GWLP_USERDATA, 0),
            WM_ACTIVATE if wparam.0 as u32 & 0xFFFF == WA_INACTIVE => {
                let focus = GetFocus();
                let is_ours = IsChild(window, focus).as_bool();
                SetWindowLongPtrW(window, FOCUS, if is_ours { focus.0 as isize } else { 0 });
            }
            // Windows would leave it at that, and then no control would have the keyboard.
            WM_SETFOCUS => {
                let focus = HWND(SetWindowLongPtrW(window, FOCUS, 0) as *mut c_void);
                if IsChild(window, focus).as_bool() && IsWindowEnabled(focus).as_bool() {
                    let _ = SetFocus(Some(focus));
                }
            }
            _ => {}
        }
        match handler.as_ref().and_then(|handler| handler.message(message, wparam, lparam)) {
            Some(result) => result,
            None => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}

/// Handles messages until the program should end. `dialog` gets the usual keyboard navigation.
pub fn run_messages(dialog: Option<HWND>) {
    let mut message = MSG::default();
    // SAFETY: the usual message loop. GetMessageW returns -1 on errors, which can't happen here.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if !dialog.is_some_and(|dialog| IsDialogMessageW(dialog, &message).as_bool()) {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

/// Shows a window in front of its owner, which has to wait, until `done` is set, and then ends it.
/// `focus` gets the keyboard at first. `take_key` hears of every message before it is handled in the
/// usual way, and returns true if that isn't necessary any more.
pub fn run_dialog(window: HWND, owner: HWND, focus: HWND, done: &Cell<bool>, take_key: impl Fn(&MSG) -> bool) {
    hide_cues(window);
    let mut message = MSG::default();
    // SAFETY: the usual message loop. The callers own both windows.
    unsafe {
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(focus));
        while !done.get() && GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if !take_key(&message) && !IsDialogMessageW(window, &message).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if message.message == WM_QUIT {
            // The main window was closed meanwhile. Its own loop has to hear about that, too.
            PostQuitMessage(0);
        }
        // In this order the owner comes to the front again rather than another program.
        let _ = EnableWindow(owner, true);
        let _ = DestroyWindow(window);
        let _ = SetForegroundWindow(owner);
    }
}

/// The window that is in front among this one and those that it has opened, directly or not. That is
/// the only one a message can belong to, because it would be hidden behind it otherwise.
pub fn front(window: HWND) -> HWND {
    // SAFETY: plain query.
    unsafe { GetLastActivePopup(window) }
}

/// Shows underlined letters and where the keyboard is only once someone uses the keyboard.
pub fn hide_cues(window: HWND) {
    send(window, WM_CHANGEUISTATE, UIS_INITIALIZE as usize, 0);
}

/// Whether a control should show that it has the keyboard.
pub fn shows_focus(control: HWND) -> bool {
    // SAFETY: plain query.
    let has_focus = unsafe { GetFocus() } == control;
    has_focus && send(control, WM_QUERYUISTATE, 0, 0) & UISF_HIDEFOCUS as isize == 0
}

/// Gives controls their places, all at once and without copying pixels that may already belong to
/// another one. Lengths are in units of 1/96 inch, whatever the screen.
pub struct Layout {
    window: HWND,
    dpi: i32,
    batch: Cell<HDWP>,
    pub width: i32,
    pub height: i32,
}

impl Layout {
    pub fn new(window: HWND, dpi: u32) -> Self {
        let (mut area, dpi) = (RECT::default(), dpi as i32);
        // SAFETY: plain calls with our own window.
        let batch = unsafe {
            let _ = GetClientRect(window, &mut area);
            BeginDeferWindowPos(32).unwrap_or_default()
        };
        let units = |pixels: i32| pixels * 96 / dpi;
        Layout { window, dpi, batch: Cell::new(batch), width: units(area.right), height: units(area.bottom) }
    }

    pub fn place(&self, id: i32, x: i32, y: i32, width: i32, height: i32) {
        let scaled = |length: i32| length * self.dpi / 96;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
        // SAFETY: moves one of our controls.
        let batch = unsafe {
            let control = GetDlgItem(Some(self.window), id).unwrap_or_default();
            let (x, y, width, height) = (scaled(x), scaled(y), scaled(width), scaled(height));
            DeferWindowPos(self.batch.get(), control, None, x, y, width, height, flags)
        };
        self.batch.set(batch.unwrap_or_default());
    }
}

impl Drop for Layout {
    fn drop(&mut self) {
        // SAFETY: the batch is ours.
        let _ = unsafe { EndDeferWindowPos(self.batch.get()) };
    }
}

/// Switches between an ordinary window and one that covers its whole monitor.
#[derive(Default)]
pub struct FullScreen(Cell<Option<(WINDOWPLACEMENT, isize)>>);

impl FullScreen {
    pub fn is_on(&self) -> bool {
        self.0.get().is_some()
    }

    pub fn toggle(&self, window: HWND) {
        let keep = SWP_NOOWNERZORDER | SWP_FRAMECHANGED;
        // SAFETY: plain calls with our own window; the struct has the size it claims.
        unsafe {
            if let Some((place, style)) = self.0.take() {
                // If it counted as maximized already, Windows wouldn't make it the right size.
                SetWindowLongPtrW(window, GWL_STYLE, style & !(WS_MAXIMIZE.0 as isize));
                let _ = SetWindowPlacement(window, &place);
                let _ = SetWindowPos(window, None, 0, 0, 0, 0, keep | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
                return;
            }
            let mut place = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            let _ = GetWindowPlacement(window, &mut place);
            let style = GetWindowLongPtrW(window, GWL_STYLE);
            self.0.set(Some((place, style)));
            let frame = WS_CAPTION | WS_THICKFRAME | WS_MAXIMIZE;
            SetWindowLongPtrW(window, GWL_STYLE, style & !(frame.0 as isize));
            let RECT { left, top, right, bottom } = monitor_of(window).rcMonitor;
            let _ = SetWindowPos(window, Some(HWND_TOP), left, top, right - left, bottom - top, keep);
        }
    }
}

/// The monitor that a window is on.
pub fn monitor_of(window: HWND) -> MONITORINFO {
    let mut monitor = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: the struct has the size it claims.
    let _ = unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTOPRIMARY), &mut monitor) };
    monitor
}

pub fn instance() -> HINSTANCE {
    // SAFETY: asks for the running program itself.
    unsafe { GetModuleHandleW(None) }.unwrap_or_default().into()
}

/// A role that only one process can have, such as being the tray icon.
pub struct Claim(HANDLE);

impl Claim {
    /// None if another process has the role.
    pub fn new(name: PCWSTR) -> Option<Claim> {
        // SAFETY: the name is a constant.
        unsafe {
            let claim = CreateMutexW(None, false, name).ok().map(Claim)?;
            (GetLastError() != ERROR_ALREADY_EXISTS).then_some(claim)
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // SAFETY: the handle is ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Adds a button, list or the like to a window.
pub fn add_control(window: HWND, id: i32, class: PCWSTR, text: PCWSTR, style: u32) {
    let style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style);
    // SAFETY: a child window's menu parameter is its id.
    let _ = unsafe {
        let id = HMENU(id as usize as *mut c_void);
        CreateWindowExW(
            Default::default(),
            class,
            text,
            style,
            0,
            0,
            0,
            0,
            Some(window),
            Some(id),
            Some(instance()),
            None,
        )
    };
}

/// Whether a key was held down when the message was sent that is being handled.
pub fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query.
    unsafe { GetKeyState(key.0.into()) < 0 }
}

pub fn send(window: HWND, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: callers pass what the message asks for; pointers only to live data.
    unsafe { SendMessageW(window, message, Some(WPARAM(wparam)), Some(LPARAM(lparam))) }.0
}

/// Sends a message on to all controls of a window, which wouldn't hear about it otherwise.
pub fn pass_on(window: HWND, message: u32) {
    unsafe extern "system" fn pass_on(control: HWND, message: LPARAM) -> BOOL {
        send(control, message.0 as u32, 0, 0);
        true.into()
    }
    // SAFETY: the callback runs only during the call.
    let _ = unsafe { EnumChildWindows(Some(window), Some(pass_on), LPARAM(message as isize)) };
}

pub fn text_of(window: HWND) -> String {
    // SAFETY: the buffer has the size the call is told.
    unsafe {
        let mut text = vec![0; GetWindowTextLengthW(window) as usize + 1];
        let length = GetWindowTextW(window, &mut text) as usize;
        String::from_utf16_lossy(&text[..length])
    }
}

/// Leaves the control alone if nothing changes, which avoids flicker.
pub fn set_text(window: HWND, text: &str) {
    if text_of(window) != text {
        // SAFETY: the string outlives the call.
        let _ = unsafe { SetWindowTextW(window, &HSTRING::from(text)) };
    }
}

/// Zero-terminated UTF-16, for structs that need a pointer to it.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Copies text into a buffer that Windows provides, cutting it off if necessary.
///
/// # Safety
/// `buffer` must have room for `size` characters.
pub unsafe fn copy_text(text: &str, buffer: PWSTR, size: i32) {
    if buffer.is_null() || size < 1 {
        return;
    }
    // SAFETY: promised by the caller.
    let buffer = unsafe { std::slice::from_raw_parts_mut(buffer.0, size as usize) };
    let mut units = text.encode_utf16();
    for target in &mut buffer[..size as usize - 1] {
        *target = units.next().unwrap_or(0);
    }
    buffer[size as usize - 1] = 0;
}

pub fn list_add_column(list: HWND, index: usize, format: LVCOLUMNW_FORMAT, title: PCWSTR) {
    let title = PWSTR(title.0.cast_mut());
    let column = LVCOLUMNW { mask: LVCF_FMT | LVCF_TEXT, fmt: format, pszText: title, ..Default::default() };
    send(list, LVM_INSERTCOLUMNW, index, &raw const column as isize);
}

/// Adds a row to the end of a list.
pub fn list_add_row(list: HWND, texts: &[&str]) {
    let row = send(list, LVM_GETITEMCOUNT, 0, 0) as i32;
    for (column, text) in texts.iter().enumerate() {
        let mut text = wide(text);
        let (mask, text) = (LVIF_TEXT, PWSTR(text.as_mut_ptr()));
        let item = LVITEMW { mask, iItem: row, iSubItem: column as i32, pszText: text, ..Default::default() };
        let message = if column == 0 { LVM_INSERTITEMW } else { LVM_SETITEMW };
        send(list, message, 0, &raw const item as isize);
    }
}

pub fn list_set_state(list: HWND, row: usize, state: u32, mask: u32) {
    let (state, mask) = (LIST_VIEW_ITEM_STATE_FLAGS(state), LIST_VIEW_ITEM_STATE_FLAGS(mask));
    let item = LVITEMW { state, stateMask: mask, ..Default::default() };
    send(list, LVM_SETITEMSTATE, row, &raw const item as isize);
}

/// Which of the pictures in a list can be seen at the moment. They are arranged in rows from top to
/// bottom, so their order can be searched.
pub fn list_visible(list: HWND, count: usize) -> Range<usize> {
    let mut area = RECT::default();
    // SAFETY: plain query.
    let _ = unsafe { GetClientRect(list, &mut area) };
    let place_of = |index: &usize| {
        let mut place = RECT { left: LVIR_BOUNDS as i32, ..Default::default() };
        send(list, LVM_GETITEMRECT, *index, &raw mut place as isize);
        place
    };
    let indexes: Vec<_> = (0..count).collect();
    let first = indexes.partition_point(|index| place_of(index).bottom <= 0);
    let end = indexes.partition_point(|index| place_of(index).top < area.bottom);
    first.min(end)..end
}

pub fn list_selected(list: HWND) -> Option<usize> {
    usize::try_from(send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize)).ok()
}

/// The row or picture where the keyboard is.
pub fn list_focused(list: HWND) -> Option<usize> {
    usize::try_from(send(list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize)).ok()
}

/// Shows a text in the middle of an empty list, as the answer to LVN_GETEMPTYMARKUP.
///
/// # Safety
/// `lparam` must be that of the notification.
pub unsafe fn list_empty_text(lparam: LPARAM, text: &str) -> LRESULT {
    // SAFETY: promised by the caller; the array has room for much more than our texts.
    unsafe {
        let markup = &mut *(lparam.0 as *mut NMLVEMPTYMARKUP);
        markup.dwFlags = EMF_CENTERED;
        copy_text(text, PWSTR(markup.szMarkup.as_mut_ptr()), markup.szMarkup.len() as i32);
    }
    LRESULT(1)
}

/// A shade between the background of lists (0) and their text (255), whatever the colors of Windows
/// are at the moment. As blue, green, red and opacity.
pub fn shade(weight: u32) -> [u8; 4] {
    // SAFETY: plain queries.
    let (ground, text) = unsafe { (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT)) };
    let mix = |shift: u32| {
        let (ground, text) = (ground >> shift & 0xFF, text >> shift & 0xFF);
        ((ground * (255 - weight) + text * weight) / 255) as u8
    };
    [mix(16), mix(8), mix(0), 0xFF]
}

/// The font Windows uses for its own dialogs, and a heavier one for headings.
pub struct Fonts {
    pub normal: HFONT,
    pub heading: HFONT,
}

impl Fonts {
    pub fn new(dpi: u32) -> Self {
        let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        // SAFETY: the struct has the size it claims.
        unsafe {
            let target = Some((&raw mut metrics).cast::<c_void>());
            let _ = SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, metrics.cbSize, target, 0, dpi);
            let normal = CreateFontIndirectW(&metrics.lfMessageFont);
            metrics.lfMessageFont.lfWeight = 600;
            Fonts { normal, heading: CreateFontIndirectW(&metrics.lfMessageFont) }
        }
    }

    /// Uses the fonts for every control in a window.
    pub fn apply(&self, window: HWND, headings: &[i32]) {
        unsafe extern "system" fn apply(control: HWND, fonts: LPARAM) -> BOOL {
            // SAFETY: the pointer comes from the call below.
            let (fonts, headings) = unsafe { &*(fonts.0 as *const (&Fonts, &[i32])) };
            // SAFETY: a plain query.
            let id = unsafe { GetDlgCtrlID(control) };
            let font = if headings.contains(&id) { fonts.heading } else { fonts.normal };
            send(control, WM_SETFONT, font.0 as usize, 1);
            true.into()
        }
        let context = (self, headings);
        // SAFETY: the callback runs only during the call.
        let _ = unsafe { EnumChildWindows(Some(window), Some(apply), LPARAM(&raw const context as isize)) };
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        // SAFETY: the fonts are ours, and the controls have been given others or are gone.
        unsafe {
            let _ = DeleteObject(self.normal.into());
            let _ = DeleteObject(self.heading.into());
        }
    }
}

/// Opens a file, a folder or a link in the program that Windows uses for it. The window doesn't
/// wait for that: it can take long, for example if Windows has to ask for a program first.
pub fn open(what: &str) {
    let what = what.to_string();
    thread::spawn(move || {
        let _com = Com::new();
        // Null stands for whatever a double-click does. Paint, for one, may "edit" but not "open".
        let verb = PCWSTR::null();
        // SAFETY: COM is initialised, and the strings outlive the call.
        let result = unsafe { ShellExecuteW(None, verb, &HSTRING::from(&what), None, None, SW_SHOWNORMAL) };
        // Values up to 32 are errors, for historical reasons.
        if result.0 as usize <= 32 {
            show_error(None, &format!("Windows couldn't open {what}."));
        }
    });
}

/// Lets the user choose a folder. None if they change their mind.
pub fn pick_folder(owner: HWND, title: PCWSTR) -> Option<PathBuf> {
    let _com = Com::new();
    // SAFETY: COM is initialised, and the path is copied before it is freed.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        dialog.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.SetTitle(title).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        Some(path.into())
    }
}

pub fn confirm(owner: HWND, question: &str) -> bool {
    // SAFETY: the strings outlive the call.
    unsafe { MessageBoxW(Some(owner), &HSTRING::from(question), TITLE, MB_YESNO | MB_ICONQUESTION) == IDYES }
}

pub fn show_error(owner: Option<HWND>, text: &str) {
    // SAFETY: the strings outlive the call.
    unsafe { MessageBoxW(owner, &HSTRING::from(text), TITLE, MB_OK | MB_ICONWARNING) };
}
