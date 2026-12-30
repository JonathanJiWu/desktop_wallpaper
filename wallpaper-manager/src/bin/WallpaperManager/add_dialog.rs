//! Asks for a repository, helping to find one on GitHub.

use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use wallpaper_manager::app::App;
use wallpaper_manager::github::Repo;
use wallpaper_manager::source::Source;
use wallpaper_manager::{Error, text};
use windows::Win32::Foundation::*;
use windows::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_NOPREFIX};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::ui::{self, Fonts, Handler, send, set_text, text_of};

/// The results of a search have arrived.
const FOUND: u32 = WM_APP + 2;

/// Buttons with these ids are pressed by the Enter and Escape keys.
const ADD: i32 = IDOK.0;
const CANCEL: i32 = IDCANCEL.0;
const LABEL: i32 = 200;
const LINK: i32 = 201;
const SEARCH: i32 = 202;
const RESULTS_LABEL: i32 = 203;
const RESULTS: i32 = 204;
const VISIT: i32 = 205;

type Found = (u32, Result<Vec<Repo>, Error>);

struct Dialog {
    app: &'static App<'static>,
    window: HWND,
    found: Receiver<Found>,
    tell: Sender<Found>,
    /// The number of the latest search; the results of earlier ones don't matter.
    search: Cell<u32>,
    repos: RefCell<Vec<Repo>>,
    answer: RefCell<Option<String>>,
    done: Cell<bool>,
}

/// Returns the link or name of a repository, or None if the user changes their mind.
pub fn ask(owner: HWND, app: &'static App<'static>, link: &str) -> Option<String> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let title = w!("Add wallpapers from GitHub");
    let window = ui::create_window::<Dialog>(w!("WallpaperManagerAdd"), title, style, Some(owner)).ok()?;
    let (tell, found) = channel();
    let dialog = Dialog {
        app,
        window,
        found,
        tell,
        search: Cell::new(0),
        repos: RefCell::default(),
        answer: RefCell::default(),
        done: Cell::new(false),
    };
    // SAFETY: the owner outlives this function, which also ends the dialog.
    unsafe {
        let dpi = GetDpiForWindow(owner);
        dialog.create_controls(dpi, link);
        let fonts = Fonts::new(dpi);
        fonts.apply(window, &[]);
        ui::set_handler(window, &dialog);
        dialog.start_search("");

        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetFocus(Some(dialog.item(LINK)));
        let mut message = MSG::default();
        while !dialog.done.get() && GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let enter = message.message == WM_KEYDOWN && message.wParam.0 == usize::from(VK_RETURN.0);
            if enter && message.hwnd == dialog.item(LINK) {
                // The usual handling would do nothing while the Add button is disabled.
                dialog.add_or_search();
            } else if !IsDialogMessageW(window, &message).as_bool() {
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
    dialog.answer.take()
}

impl Handler for Dialog {
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_COMMAND => self.command((wparam.0 & 0xFFFF) as i32, (wparam.0 >> 16) as u32),
            WM_NOTIFY => {
                // SAFETY: that is what this message comes with.
                let header = unsafe { &*(lparam.0 as *const NMHDR) };
                match header.code {
                    LVN_ITEMCHANGED => self.take_selected(),
                    LVN_ITEMACTIVATE => self.command(ADD, BN_CLICKED),
                    _ => {}
                }
            }
            FOUND => self.show_results(),
            WM_CLOSE => self.done.set(true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Dialog {
    fn create_controls(&self, dpi: u32, link: &str) {
        let scaled = |length: i32| length * dpi as i32 / 96;
        let window = self.window;
        let tab = WS_TABSTOP.0;
        let list = tab | WS_BORDER.0 | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS | LVS_NOSORTHEADER;
        let explanation = w!("&Link of a GitHub repository or of a folder in it, or words to search for:");
        for (id, class, text, style, (x, y, width, height)) in [
            (LABEL, w!("Static"), explanation, 0, (12, 12, 616, 18)),
            (LINK, w!("Edit"), PCWSTR::null(), tab | WS_BORDER.0 | ES_AUTOHSCROLL as u32, (12, 34, 522, 24)),
            (SEARCH, w!("Button"), w!("&Search"), tab, (542, 33, 86, 26)),
            (RESULTS_LABEL, w!("Static"), PCWSTR::null(), SS_ENDELLIPSIS.0 | SS_NOPREFIX.0, (12, 72, 616, 18)),
            (RESULTS, w!("SysListView32"), PCWSTR::null(), list, (12, 94, 616, 290)),
            (VISIT, w!("Button"), w!("&View on GitHub"), tab, (12, 394, 120, 26)),
            (ADD, w!("Button"), w!("&Add"), tab | BS_DEFPUSHBUTTON as u32, (448, 394, 86, 26)),
            (CANCEL, w!("Button"), w!("Cancel"), tab, (542, 394, 86, 26)),
        ] {
            ui::add_control(window, id, class, text, style);
            // SAFETY: moves the control just created.
            let _ = unsafe { MoveWindow(self.item(id), scaled(x), scaled(y), scaled(width), scaled(height), false) };
        }
        set_text(self.item(LINK), link);
        send(self.item(LINK), EM_SETSEL, 0, -1);
        self.enable_buttons();

        let results = self.item(RESULTS);
        let style = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP;
        send(results, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, style as isize);
        for (index, (title, format, width)) in [
            (w!("Repository"), LVCFMT_LEFT, 210),
            (w!("Stars"), LVCFMT_RIGHT, 56),
            (w!("Size"), LVCFMT_RIGHT, 66),
            (w!("Description"), LVCFMT_LEFT, 262),
        ]
        .into_iter()
        .enumerate()
        {
            ui::list_add_column(results, index, format, title);
            send(results, LVM_SETCOLUMNWIDTH, index, scaled(width) as isize);
        }

        // SAFETY: plain calls with our own windows.
        unsafe {
            let _ = SetWindowTheme(results, w!("Explorer"), PCWSTR::null());
            let mut size = RECT { right: scaled(640), bottom: scaled(432), ..Default::default() };
            let style = WINDOW_STYLE(GetWindowLongPtrW(window, GWL_STYLE) as u32);
            let _ = AdjustWindowRectEx(&mut size, style, false, Default::default());
            let (width, height) = (size.right - size.left, size.bottom - size.top);
            let mut over = RECT::default();
            let owner = GetWindow(window, GW_OWNER).unwrap_or_default();
            let _ = GetWindowRect(owner, &mut over);
            let (x, y) = ((over.left + over.right - width) / 2, (over.top + over.bottom - height) / 2);
            let _ = MoveWindow(window, x.max(0), y.max(0), width, height, false);
        }
    }

    fn item(&self, id: i32) -> HWND {
        // SAFETY: every id was given to a control.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
    }

    fn link(&self) -> Option<String> {
        let text = text_of(self.item(LINK));
        Source::parse(&text).is_ok().then_some(text)
    }

    fn command(&self, id: i32, code: u32) {
        match (id, code) {
            (LINK, EN_CHANGE) => self.enable_buttons(),
            (ADD, BN_CLICKED) => self.add_or_search(),
            (SEARCH, BN_CLICKED) => self.start_search(&text_of(self.item(LINK))),
            (VISIT, BN_CLICKED) => {
                if let Some(source) = self.link().and_then(|link| Source::parse(&link).ok()) {
                    ui::open(self.window, &source.url());
                }
            }
            (CANCEL, BN_CLICKED) => self.done.set(true),
            _ => {}
        }
    }

    fn add_or_search(&self) {
        match self.link() {
            Some(link) => {
                *self.answer.borrow_mut() = Some(link);
                self.done.set(true);
            }
            None => self.start_search(&text_of(self.item(LINK))),
        }
    }

    fn enable_buttons(&self) {
        let valid = self.link().is_some();
        for id in [ADD, VISIT] {
            // SAFETY: one of our controls.
            let _ = unsafe { EnableWindow(self.item(id), valid) };
        }
    }

    fn start_search(&self, words: &str) {
        self.search.set(self.search.get() + 1);
        set_text(self.item(RESULTS_LABEL), "Searching GitHub...");
        let (app, tell, number, words) = (self.app, self.tell.clone(), self.search.get(), words.trim().to_string());
        let window = self.window.0 as isize;
        thread::spawn(move || {
            let _ = tell.send((number, app.search(&words)));
            // SAFETY: a message without pointers. The dialog may be gone, which is fine.
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut _)), FOUND, WPARAM(0), LPARAM(0)) };
        });
    }

    fn show_results(&self) {
        while let Ok((number, result)) = self.found.try_recv() {
            if number != self.search.get() {
                continue;
            }
            let (repos, message) = match result {
                Ok(repos) if repos.is_empty() => (repos, "Nothing was found. Try other words.".into()),
                Ok(repos) => (repos, "Public wallpaper repositories, most popular first:".into()),
                Err(error) => (Vec::new(), error.to_string()),
            };
            set_text(self.item(RESULTS_LABEL), &message);
            let list = self.item(RESULTS);
            self.repos.borrow_mut().clear();
            send(list, LVM_DELETEALLITEMS, 0, 0);
            for repo in &repos {
                let (stars, size) = (text::grouped(repo.stars), text::size(repo.megabytes << 20));
                ui::list_add_row(list, &[&repo.name, &stars, &size, &repo.about]);
            }
            *self.repos.borrow_mut() = repos;
        }
    }

    /// What is selected in the list goes into the text box, so that there is one place to look
    /// for what will be added.
    fn take_selected(&self) {
        let name =
            ui::list_selected(self.item(RESULTS)).and_then(|index| Some(self.repos.borrow().get(index)?.name.clone()));
        if let Some(name) = name {
            set_text(self.item(LINK), &name);
        }
    }
}
