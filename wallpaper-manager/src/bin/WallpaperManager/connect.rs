//! Connects the user's own repository on GitHub, to which wallpapers can be added.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use wallpaper_manager::Result;
use wallpaper_manager::app::App;
use wallpaper_manager::own::key_page;
use wallpaper_manager::source::Source;
use windows::Win32::Foundation::*;
use windows::Win32::System::SystemServices::SS_NOPREFIX;
use windows::Win32::UI::Controls::EM_SETCUEBANNER;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::ui::{self, Fonts, Handler, Layout, send, set_text, text_of};

pub enum Answer {
    Connected,
    /// Nothing should be added to a repository.
    PcOnly,
    /// The user has changed their mind, or has disconnected the repository.
    Nothing,
}

/// GitHub has answered.
const NEWS: u32 = WM_APP + 2;

const CONNECT: i32 = IDOK.0;
const CANCEL: i32 = IDCANCEL.0;
const INTRODUCTION: i32 = 400;
const LINK_LABEL: i32 = 401;
const LINK: i32 = 402;
const KEY_LABEL: i32 = 403;
const KEY: i32 = 404;
const GET_KEY: i32 = 405;
const HELP: i32 = 406;
const STATUS: i32 = 407;
const PC_ONLY: i32 = 408;
const DISCONNECT: i32 = 409;

/// In units of 1/96 inch.
const SIZE: (i32, i32) = (560, 330);

struct Connect {
    app: &'static App<'static>,
    window: HWND,
    dpi: u32,
    _fonts: Fonts,
    tell: Sender<Result<Source>>,
    news: Receiver<Result<Source>>,
    answer: RefCell<Answer>,
    /// Whether someone is waiting for the answer of GitHub, for the thread that asks.
    is_open: Arc<AtomicBool>,
    done: Cell<bool>,
}

/// Lets the user connect a repository, or another one. If this is in the way of something that they
/// were about to do, `is_needed` offers to do it without.
pub fn ask(owner: HWND, app: &'static App<'static>, is_needed: bool) -> Answer {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let title = w!("My repository on GitHub");
    let class = w!("WallpaperManagerConnect");
    let Ok(window) = ui::create_window::<Connect>(class, title, style, Some(owner)) else { return Answer::Nothing };
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let settings = app.settings();
    let current = settings.repository.as_ref().map(Source::name);
    create_controls(window, current.is_some(), is_needed);
    let fonts = Fonts::new(dpi);
    fonts.apply(window, &[]);
    let (tell, news) = channel();
    let connect = Connect {
        app,
        window,
        dpi,
        _fonts: fonts,
        tell,
        news,
        answer: RefCell::new(Answer::Nothing),
        is_open: Arc::new(AtomicBool::new(true)),
        done: Cell::new(false),
    };
    connect.find_place(owner);
    connect.layout();
    // The user's own repository is probably one of the collections.
    for name in settings.collections.iter().filter(|collection| collection.source.is_some()).map(|other| other.name()) {
        send(connect.item(LINK), CB_ADDSTRING, 0, ui::wide(&name).as_ptr() as isize);
    }
    set_text(connect.item(LINK), current.as_deref().unwrap_or_default());
    let has_key = app.github.key().is_some();
    let hint = if has_key { w!("Only for a new key") } else { w!("github_pat_...") };
    send(connect.item(KEY), EM_SETCUEBANNER, 1, hint.0 as isize);
    ui::set_handler(window, &connect);
    let missing = if current.is_some() && !has_key { KEY } else { LINK };
    ui::run_dialog(window, owner, connect.item(missing), &connect.done, |_| false);
    connect.is_open.store(false, Ordering::Relaxed);
    connect.answer.into_inner()
}

fn create_controls(window: HWND, is_connected: bool, is_needed: bool) {
    const STATIC: PCWSTR = w!("Static");
    const BUTTON: PCWSTR = w!("Button");
    let (tab, none) = (WS_TABSTOP.0, PCWSTR::null());
    let plain = SS_NOPREFIX.0;
    let introduction = w!(
        "Wallpapers that you select while browsing can be added to a repository of your own on GitHub. Which one is it?"
    );
    let help = w!(
        "GitHub wants a key before it lets a program change your repository. The page is already filled in: only choose your repository under \"Repository access\", click \"Generate token\" and copy the key. Windows keeps it for you like a password."
    );
    for (id, class, text, style) in [
        (INTRODUCTION, STATIC, introduction, plain),
        (LINK_LABEL, STATIC, w!("&Repository, or a folder in it:"), 0),
        (LINK, w!("ComboBox"), none, tab | WS_VSCROLL.0 | (CBS_DROPDOWN | CBS_AUTOHSCROLL) as u32),
        (KEY_LABEL, STATIC, w!("&Key:"), 0),
        (KEY, w!("Edit"), none, tab | WS_BORDER.0 | (ES_AUTOHSCROLL | ES_PASSWORD) as u32),
        (GET_KEY, BUTTON, w!("&Get a key from GitHub"), tab),
        (HELP, STATIC, help, plain),
        (STATUS, STATIC, none, plain),
        (DISCONNECT, BUTTON, w!("&Disconnect"), tab),
        (PC_ONLY, BUTTON, w!("&This PC only"), tab),
        (CONNECT, BUTTON, w!("&Connect"), tab | BS_DEFPUSHBUTTON as u32),
        (CANCEL, BUTTON, w!("Cancel"), tab),
    ] {
        // They share a place. Someone who is adding wallpapers doesn't want to disconnect anything.
        let is_useless = match id {
            DISCONNECT => !is_connected || is_needed,
            PC_ONLY => !is_needed,
            _ => false,
        };
        if !is_useless {
            ui::add_control(window, id, class, text, style);
        }
    }
}

impl Handler for Connect {
    fn message(&self, message: u32, wparam: WPARAM, _: LPARAM) -> Option<LRESULT> {
        match message {
            WM_COMMAND => self.command((wparam.0 & 0xFFFF) as i32, (wparam.0 >> 16) as u32),
            NEWS => {
                while let Ok(result) = self.news.try_recv() {
                    match result {
                        Ok(_) => self.close(Answer::Connected),
                        Err(error) => {
                            set_text(self.item(STATUS), &error.to_string());
                            self.enable(true);
                            self.focus(KEY);
                        }
                    }
                }
            }
            WM_CLOSE => self.done.set(true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Connect {
    fn item(&self, id: i32) -> HWND {
        // SAFETY: plain query. Not every button is always there.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
    }

    fn find_place(&self, owner: HWND) {
        let scaled = |length: i32| length * self.dpi as i32 / 96;
        let mut size = RECT { right: scaled(SIZE.0), bottom: scaled(SIZE.1), ..Default::default() };
        let mut over = RECT::default();
        // SAFETY: plain calls with our own windows.
        unsafe {
            let style = WINDOW_STYLE(GetWindowLongPtrW(self.window, GWL_STYLE) as u32);
            let _ = AdjustWindowRectExForDpi(&mut size, style, false, Default::default(), self.dpi);
            let _ = GetWindowRect(owner, &mut over);
            let (width, height) = (size.right - size.left, size.bottom - size.top);
            let (x, y) = ((over.left + over.right - width) / 2, (over.top + over.bottom - height) / 2);
            let _ = MoveWindow(self.window, x, y.max(over.top), width, height, false);
        }
    }

    fn layout(&self) {
        let layout = Layout::new(self.window, self.dpi);
        let (width, height) = (layout.width, layout.height);
        let (rest, buttons) = (width - 24, height - 38);
        for (id, x, y, w, h) in [
            (INTRODUCTION, 12, 12, rest, 34),
            (LINK_LABEL, 12, 56, rest, 18),
            (LINK, 12, 76, rest, 200),
            (KEY_LABEL, 12, 112, rest, 18),
            (KEY, 12, 132, rest - 178, 24),
            (GET_KEY, width - 182, 131, 170, 26),
            (HELP, 12, 166, rest, 66),
            (STATUS, 12, 238, rest, 50),
            (DISCONNECT, 12, buttons, 100, 26),
            (PC_ONLY, 12, buttons, 100, 26),
            (CONNECT, width - 192, buttons, 86, 26),
            (CANCEL, width - 98, buttons, 86, 26),
        ] {
            if !self.item(id).is_invalid() {
                layout.place(id, x, y, w, h);
            }
        }
    }

    fn enable(&self, on: bool) {
        for id in [LINK, KEY, GET_KEY, DISCONNECT, PC_ONLY, CONNECT] {
            // SAFETY: one of our controls, or none.
            let _ = unsafe { EnableWindow(self.item(id), on) };
        }
    }

    fn focus(&self, id: i32) {
        // SAFETY: one of our controls.
        let _ = unsafe { SetFocus(Some(self.item(id))) };
    }

    fn close(&self, answer: Answer) {
        *self.answer.borrow_mut() = answer;
        self.done.set(true);
    }

    fn command(&self, id: i32, code: u32) {
        if code != BN_CLICKED {
            return;
        }
        match id {
            GET_KEY => {
                ui::open(&key_page(&text_of(self.item(LINK))));
                // That is where the key goes when the user comes back with it.
                self.focus(KEY);
            }
            CONNECT => self.connect(),
            PC_ONLY => self.close(Answer::PcOnly),
            DISCONNECT => match self.app.disconnect() {
                Ok(()) => self.close(Answer::Nothing),
                Err(error) => set_text(self.item(STATUS), &error.to_string()),
            },
            CANCEL => self.close(Answer::Nothing),
            _ => {}
        }
    }

    fn connect(&self) {
        let (link, key) = (text_of(self.item(LINK)), text_of(self.item(KEY)));
        let key = Some(key.trim().to_string()).filter(|key| !key.is_empty());
        let problem = match Source::parse(&link) {
            Err(error) => Some((LINK, error.to_string())),
            Ok(_) if key.is_none() && self.app.github.key().is_none() => {
                Some((KEY, "Paste the key that GitHub gives you.".into()))
            }
            Ok(_) => None,
        };
        if let Some((place, problem)) = problem {
            self.focus(place);
            return set_text(self.item(STATUS), &problem);
        }
        set_text(self.item(STATUS), "Asking GitHub...");
        self.focus(CANCEL);
        self.enable(false);
        let (app, tell, window) = (self.app, self.tell.clone(), self.window.0 as isize);
        let is_open = self.is_open.clone();
        thread::spawn(move || {
            let _ = tell.send(app.connect(&link, key.as_deref(), &|| is_open.load(Ordering::Relaxed)));
            // SAFETY: a message without pointers. The window may be gone, which is fine.
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut _)), NEWS, WPARAM(0), LPARAM(0)) };
        });
    }
}
