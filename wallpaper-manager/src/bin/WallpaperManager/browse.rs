//! The window for browsing. It finds repositories on GitHub, shows what they have, and adds whole
//! repositories or single wallpapers.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use wallpaper_manager::app::App;
use wallpaper_manager::github::{Listing, RemoteImage, Repo};
use wallpaper_manager::own::Choice;
use wallpaper_manager::preview::Preview;
use wallpaper_manager::source::Source;
use wallpaper_manager::store::{Collection, Destination, MY_WALLPAPERS};
use wallpaper_manager::{Error, text};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX, SS_RIGHT};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::connect::{self, Answer};
use crate::gallery::{self, Item};
use crate::thumbnails::{Contents, Reader, Thumbnail, Thumbnails};
use crate::ui::{self, Fonts, FullScreen, Handler, Layout, send, set_text, text_of};

/// Another thread has found something out.
const NEWS: u32 = WM_APP + 2;
/// Thumbnails are missing.
const LOAD_THUMBNAILS: u32 = WM_APP + 3;
/// Wallpapers that were chosen have been added, except those that are missing.
const PICKED: u32 = WM_APP + 4;
/// The main window has something to say.
const SAY: u32 = WM_APP + 5;
/// The main window has begun to download or add something, or is done with everything.
const BUSY: u32 = WM_APP + 6;

/// The timer that runs while something else may follow, and its milliseconds: after a selection, and
/// while someone types. Half a name can be that of another repository, and GitHub answers only so
/// many questions an hour.
const PAUSE: usize = 1;
const AFTER_SELECTING: u32 = 300;
const WHILE_TYPING: u32 = 1200;

/// Buttons with these ids are pressed by the Enter and Escape keys.
const ADD: i32 = IDOK.0;
const CANCEL: i32 = IDCANCEL.0;
const LABEL: i32 = 200;
const LINK: i32 = 201;
const SEARCH: i32 = 202;
const RESULTS_LABEL: i32 = 203;
const RESULTS: i32 = 204;
const VISIT: i32 = 205;
const SUMMARY: i32 = 206;
const ABOUT: i32 = 207;
const PREVIEWS: i32 = 208;
const FULL_SCREEN: i32 = 209;
const VIEW: i32 = 210;
const TO_LABEL: i32 = 211;
const TO: i32 = 212;
const ADD_CHOSEN: i32 = 213;
/// What is going on, or what can be done.
const STATUS: i32 = 214;
const STOP: i32 = 215;

/// Lengths in units of 1/96 inch: the columns with the stars and the size of a repository, the space
/// between pictures, how wide they should be, and the least that the window needs.
const STARS: i32 = 54;
const SIZE: i32 = 62;
const GAP: i32 = 8;
const PICTURE: i32 = 300;
const SMALLEST: (i32, i32) = (1000, 520);

/// The order in which they are offered, which is that of [`Destination::ALL`].
const DESTINATIONS: [&str; 3] = ["My repository and this PC", "This PC only", "My repository only"];

enum News {
    /// The results of the search with this number.
    Found(u32, Result<Vec<Repo>, Error>),
    /// What the repository with this link has.
    Preview(String, Result<Preview, Error>),
    Thumbnail(Thumbnail),
    /// The ids of all wallpapers in the user's own repository.
    InRepository(HashSet<String>),
}

/// The link or name of a repository that is to be added, and what it has if that is known.
pub type Wish = (String, Option<Listing>);

/// How the main window reaches this one while it is open.
#[derive(Default)]
pub struct Contact {
    window: Cell<Option<HWND>>,
    said: RefCell<String>,
    is_busy: Cell<bool>,
    /// The ids of wallpapers that couldn't be added.
    missing: RefCell<Vec<String>>,
}

impl Contact {
    /// A number that stands for the window that is open.
    pub fn number(&self) -> isize {
        self.window.get().map_or(0, |window| window.0 as isize)
    }

    /// Tells the window whether there is something that could be stopped.
    pub fn set_busy(&self, on: bool) {
        self.is_busy.set(on);
        if let Some(window) = self.window.get() {
            send(window, BUSY, 0, 0);
        }
    }

    /// Lets the window say something about that.
    pub fn say(&self, text: &str) {
        *self.said.borrow_mut() = text.into();
        if let Some(window) = self.window.get() {
            send(window, SAY, 0, 0);
        }
    }

    /// Tells the window that wallpapers have been added which were chosen in the one with this number,
    /// except those with the ids that are missing. It may be another window by now.
    pub fn picked(&self, number: isize, missing: Vec<String>) {
        if let Some(window) = self.window.get() {
            *self.missing.borrow_mut() = if window.0 as isize == number { missing } else { Vec::new() };
            send(window, PICKED, 0, 0);
        }
    }
}

struct Browser<'a> {
    app: &'static App<'static>,
    contact: &'a Contact,
    window: HWND,
    dpi: Cell<u32>,
    fonts: RefCell<Fonts>,
    news: Receiver<News>,
    tell: Arc<dyn Fn(News) + Send + Sync>,
    /// The number of the latest search; the results of earlier ones don't matter.
    search: Cell<u32>,
    search_failed: Cell<bool>,
    repos: RefCell<Vec<Repo>>,
    /// The length of the text in the text box. If it changes by one, someone is typing.
    length: Cell<usize>,
    /// The repository whose wallpapers are shown.
    source: RefCell<Option<Source>>,
    /// Goes up with every other one. What is being loaded for earlier ones isn't needed any more.
    turn: Arc<AtomicU32>,
    /// Why it can't be shown, or one of its pictures.
    problem: RefCell<Option<Error>>,
    /// What is known about repositories, by their links, and which ones GitHub has been asked
    /// about, so that it is asked only once.
    previews: RefCell<HashMap<String, Rc<Preview>>>,
    asked: RefCell<HashSet<String>>,
    contents: Arc<Contents>,
    thumbnails: Thumbnails,
    thumbnails_wanted: Cell<bool>,
    /// The ids of the wallpapers that are selected, and of those that the user has already, on this PC or
    /// in the repository.
    chosen: RefCell<HashSet<String>>,
    on_pc: RefCell<HashSet<String>>,
    in_repository: RefCell<HashSet<String>>,
    /// Where a range begins if someone clicks with the Shift key.
    anchor: Cell<usize>,
    /// What the main window has to say about the wallpapers that are being added.
    said: RefCell<Option<String>>,
    /// Begins to add single wallpapers.
    begin: &'a dyn Fn(Choice, Arc<Contents>),
    /// Ends that.
    stop: &'a dyn Fn(),
    full_screen: FullScreen,
    /// Set while the user drags the border of the window.
    sizing: Cell<bool>,
    wish: RefCell<Option<Wish>>,
    done: Cell<bool>,
}

/// Lets the user browse. Meanwhile, `begin` adds single wallpapers, and `stop` ends that. Returns the
/// repository that is to be added as a whole, if that is how it ends.
pub fn browse(
    owner: HWND,
    app: &'static App<'static>,
    link: &str,
    contact: &Contact,
    begin: &dyn Fn(Choice, Arc<Contents>),
    stop: &dyn Fn(),
) -> Option<Wish> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_MAXIMIZEBOX | WS_CLIPCHILDREN;
    let title = w!("Add wallpapers from GitHub");
    let window = ui::create_window::<Browser>(w!("WallpaperManagerAdd"), title, style, Some(owner)).ok()?;
    let (sender, news) = channel();
    let address = window.0 as isize;
    let tell: Arc<dyn Fn(News) + Send + Sync> = Arc::new(move |news| {
        let _ = sender.send(news);
        // SAFETY: a message without pointers. The window may be gone, which is fine.
        let _ = unsafe { PostMessageW(Some(HWND(address as *mut _)), NEWS, WPARAM(0), LPARAM(0)) };
    });
    let deliver = tell.clone();
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let browser = Browser {
        app,
        contact,
        window,
        dpi: Cell::new(dpi),
        fonts: RefCell::new(Fonts::new(dpi)),
        news,
        tell,
        search: Cell::new(0),
        search_failed: Cell::new(false),
        repos: RefCell::default(),
        length: Cell::new(0),
        source: RefCell::default(),
        turn: Arc::default(),
        problem: RefCell::default(),
        previews: RefCell::default(),
        asked: RefCell::default(),
        contents: Arc::default(),
        thumbnails: Thumbnails::new(6, move |thumbnail| deliver(News::Thumbnail(thumbnail))),
        thumbnails_wanted: Cell::new(false),
        chosen: RefCell::default(),
        on_pc: RefCell::new(app.own_ids()),
        in_repository: RefCell::default(),
        anchor: Cell::new(0),
        said: RefCell::default(),
        begin,
        stop,
        full_screen: FullScreen::default(),
        sizing: Cell::new(false),
        wish: RefCell::default(),
        done: Cell::new(false),
    };
    browser.create_controls();
    browser.find_place(owner);
    browser.dress();
    browser.layout();
    browser.fit_pictures();
    // Only now does the text box have its size. Before that, it would show the end of the text.
    set_text(browser.item(LINK), link);
    send(browser.item(LINK), EM_SETSEL, 0, -1);
    browser.enable_buttons();
    ui::set_handler(window, &browser);
    browser.start_search("");
    browser.look_at_repository();
    browser.look();
    browser.show_preview();
    browser.show_stop();
    contact.window.set(Some(window));
    ui::run_dialog(window, owner, browser.item(LINK), &browser.done, |message| browser.take_key(message));
    contact.window.set(None);
    browser.turn.fetch_add(1, Ordering::Relaxed);
    browser.wish.take()
}

impl Handler for Browser<'_> {
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_COMMAND => self.command((wparam.0 & 0xFFFF) as i32, (wparam.0 >> 16) as u32),
            WM_NOTIFY => return Some(LRESULT(self.notify(lparam))),
            WM_TIMER => self.look(),
            NEWS => self.take_news(),
            LOAD_THUMBNAILS => self.load_thumbnails(),
            PICKED => self.finish_choice(),
            SAY => {
                *self.said.borrow_mut() = Some(self.contact.said.borrow().clone());
                self.show_status();
            }
            BUSY => self.show_stop(),
            WM_SIZE if wparam.0 != SIZE_MINIMIZED as usize => {
                self.layout();
                if !self.sizing.get() {
                    self.fit_pictures();
                }
            }
            WM_ENTERSIZEMOVE => self.sizing.set(true),
            WM_EXITSIZEMOVE => {
                self.sizing.set(false);
                self.fit_pictures();
            }
            WM_GETMINMAXINFO => {
                // SAFETY: that is what this message comes with.
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let RECT { left, top, right, bottom } = ui::monitor_of(self.window).rcWork;
                let (width, height) = (self.scaled(SMALLEST.0), self.scaled(SMALLEST.1));
                info.ptMinTrackSize = POINT { x: width.min(right - left), y: height.min(bottom - top) };
            }
            WM_DPICHANGED => {
                self.dpi.set(wparam.0 as u32 & 0xFFFF);
                self.dress();
                // SAFETY: the message suggests a new place for the window.
                unsafe {
                    let RECT { left, top, right, bottom } = *(lparam.0 as *const RECT);
                    let _ = MoveWindow(self.window, left, top, right - left, bottom - top, true);
                }
                self.layout();
                self.fit_pictures();
            }
            WM_SYSCOLORCHANGE => {
                ui::pass_on(self.window, message);
                self.show_pictures(self.thumbnails.size());
            }
            // The Enter key adds the wallpapers that are selected, if there are any.
            DM_GETDEFID => return Some(LRESULT((DC_HASDEFID << 16) as isize | self.default_button() as isize)),
            WM_CLOSE => self.done.set(true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Browser<'_> {
    fn create_controls(&self) {
        const STATIC: PCWSTR = w!("Static");
        const BUTTON: PCWSTR = w!("Button");
        const LIST: PCWSTR = w!("SysListView32");
        let none = PCWSTR::null();
        let tab = WS_TABSTOP.0;
        let list = tab | WS_BORDER.0 | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
        let line = SS_ENDELLIPSIS.0 | SS_NOPREFIX.0;
        let explanation = w!("&Link of a GitHub repository or of a folder in it, or words to search for:");
        // In the order of the Tab key. A label right before a list also names it for screen
        // readers.
        for (id, class, text, style) in [
            (LABEL, STATIC, explanation, 0),
            (LINK, w!("Edit"), none, tab | WS_BORDER.0 | ES_AUTOHSCROLL as u32),
            (SEARCH, BUTTON, w!("&Search"), tab),
            (FULL_SCREEN, BUTTON, w!("F&ull screen (F11)"), tab),
            (RESULTS_LABEL, STATIC, none, SS_NOPREFIX.0),
            (RESULTS, LIST, none, list | LVS_REPORT | LVS_NOSORTHEADER),
            (ABOUT, STATIC, none, SS_NOPREFIX.0),
            (SUMMARY, STATIC, none, line),
            (PREVIEWS, LIST, none, list | LVS_ICON | LVS_AUTOARRANGE | LVS_OWNERDATA),
            (VISIT, BUTTON, w!("&View on GitHub"), tab),
            (VIEW, BUTTON, w!("Full si&ze"), tab),
            (TO_LABEL, STATIC, w!("Add &to:"), SS_RIGHT.0 | SS_CENTERIMAGE.0),
            (TO, w!("ComboBox"), none, tab | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0),
            (ADD_CHOSEN, BUTTON, w!("Add s&elected"), tab),
            (ADD, BUTTON, w!("&Add repository"), tab | BS_DEFPUSHBUTTON as u32),
            (CANCEL, BUTTON, w!("Close"), tab),
            (STATUS, STATIC, none, line | SS_CENTERIMAGE.0),
            (STOP, BUTTON, w!("Sto&p"), tab),
        ] {
            ui::add_control(self.window, id, class, text, style);
        }

        for (list, extra) in [(RESULTS, LVS_EX_FULLROWSELECT), (PREVIEWS, LVS_EX_INFOTIP | LVS_EX_HIDELABELS)] {
            let (list, style) = (self.item(list), extra | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP);
            send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, style as isize);
            // SAFETY: gives the list the look it has in Explorer.
            let _ = unsafe { SetWindowTheme(list, w!("Explorer"), PCWSTR::null()) };
        }
        let results = self.item(RESULTS);
        for (index, (title, format)) in
            [(w!("Repository"), LVCFMT_LEFT), (w!("Stars"), LVCFMT_RIGHT), (w!("Size"), LVCFMT_RIGHT)]
                .into_iter()
                .enumerate()
        {
            ui::list_add_column(results, index, format, title);
        }
        for text in DESTINATIONS {
            send(self.item(TO), CB_ADDSTRING, 0, ui::wide(text).as_ptr() as isize);
        }
        self.show_destination(self.app.settings().add_to);
    }

    fn scaled(&self, length: i32) -> i32 {
        length * self.dpi.get() as i32 / 96
    }

    /// Puts the window in the middle of its owner's monitor, of which it takes nearly everything.
    fn find_place(&self, owner: HWND) {
        let RECT { left, top, right, bottom } = ui::monitor_of(owner).rcWork;
        let (width, height) = (right - left, bottom - top);
        let part = |all: i32, least: i32| (all * 9 / 10).max(self.scaled(least)).min(all);
        let (w, h) = (part(width, SMALLEST.0), part(height, SMALLEST.1));
        // SAFETY: plain call with our own window.
        let _ = unsafe { MoveWindow(self.window, left + (width - w) / 2, top + (height - h) / 2, w, h, false) };
    }

    /// Fonts and columns of the right size for the screen the window is on.
    fn dress(&self) {
        let fonts = Fonts::new(self.dpi.get());
        fonts.apply(self.window, &[SUMMARY]);
        drop(self.fonts.replace(fonts));
        // As high as the buttons next to it.
        send(self.item(TO), CB_SETITEMHEIGHT, usize::MAX, self.scaled(20) as isize);
        for (column, width) in [(1, STARS), (2, SIZE)] {
            send(self.item(RESULTS), LVM_SETCOLUMNWIDTH, column, self.scaled(width) as isize);
        }
    }

    fn layout(&self) {
        let layout = Layout::new(self.window, self.dpi.get());
        let (width, height) = (layout.width, layout.height);
        let status = height - 6 - 26;
        let buttons = status - 4 - 26;
        let list_height = buttons - 10 - 94;
        // Most of the space is for the pictures.
        let list = (width / 4).clamp(280, 352);
        let x = 12 + list + 12;
        let rest = width - x - 12;
        // What goes wrong takes more words.
        let label = if self.search_failed.get() { (62, 32) } else { (72, 18) };
        for (id, x, y, w, h) in [
            (LABEL, 12, 12, width - 24, 18),
            (LINK, 12, 34, width - 24 - 94 - 138, 24),
            (SEARCH, width - 98 - 138, 33, 86, 26),
            (FULL_SCREEN, width - 142, 33, 130, 26),
            (RESULTS_LABEL, 12, label.0, list, label.1),
            (RESULTS, 12, 94, list, list_height),
            (SUMMARY, x, 72, rest, 18),
            (PREVIEWS, x, 94, rest, list_height - 38),
            (ABOUT, x, buttons - 10 - 32, rest, 32),
            (VISIT, 12, buttons, 120, 26),
            (VIEW, 140, buttons, 90, 26),
            (TO_LABEL, width - 632, buttons, 60, 26),
            (TO, width - 564, buttons, 196, 26),
            (ADD_CHOSEN, width - 360, buttons, 130, 26),
            (ADD, width - 222, buttons, 116, 26),
            (CANCEL, width - 98, buttons, 86, 26),
            (STATUS, 12, status, width - 24 - 94, 26),
            (STOP, width - 98, status, 86, 26),
        ] {
            layout.place(id, x, y, w, h);
        }
        // What the other columns, the scroll bar and the border leave.
        let name = self.scaled(list - STARS - SIZE - 24);
        send(self.item(RESULTS), LVM_SETCOLUMNWIDTH, 0, name as isize);
    }

    /// Chooses the size of the pictures: as many side by side as look good, and so large that they
    /// take up all the space.
    fn fit_pictures(&self) {
        let mut area = RECT::default();
        // SAFETY: plain queries.
        let scroll_bar = unsafe {
            let _ = GetWindowRect(self.item(PREVIEWS), &mut area);
            GetSystemMetricsForDpi(SM_CXVSCROLL, self.dpi.get())
        };
        let width = area.right - area.left - scroll_bar - self.scaled(4);
        let ideal = self.scaled(PICTURE);
        let count = ((width + ideal / 2) / ideal.max(1)).clamp(2, 5);
        let picture = (width / count - self.scaled(GAP)).max(self.scaled(80));
        let size = (picture, picture * 9 / 16);
        if size != self.thumbnails.size() {
            self.show_pictures(size);
        }
    }

    /// Starts over with pictures of this size, but at the same place in the list.
    fn show_pictures(&self, (width, height): (i32, i32)) {
        let list = self.item(PREVIEWS);
        let count = self.preview().map_or(0, |preview| preview.images.len());
        let first = ui::list_visible(list, count).start;
        let images = self.thumbnails.resize(width, height);
        let old = send(list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, images.0);
        // SAFETY: nobody uses the old list any more.
        let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
        let gap = self.scaled(GAP);
        send(list, LVM_SETICONSPACING, 0, ((height + gap) << 16 | (width + gap)) as isize);
        self.arrange(count, first);
    }

    /// Tells the list how many pictures there are and which one should be visible.
    fn arrange(&self, count: usize, visible: usize) {
        let list = self.item(PREVIEWS);
        // Windows is done after the first message. Wine has to be told to arrange the pictures and
        // to look again.
        send(list, LVM_SETITEMCOUNT, count, 0);
        send(list, LVM_ARRANGE, LVA_DEFAULT as usize, 0);
        send(list, LVM_SETITEMCOUNT, count, 0);
        // First the end, so that it is at the top.
        send(list, LVM_ENSUREVISIBLE, count.saturating_sub(1), 0);
        send(list, LVM_ENSUREVISIBLE, visible, 0);
        // SAFETY: one of our controls.
        let _ = unsafe { InvalidateRect(Some(list), None, true) };
    }

    fn item(&self, id: i32) -> HWND {
        // SAFETY: every id was given to a control.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
    }

    /// Handles keys that would otherwise do something else, or nothing.
    fn take_key(&self, message: &MSG) -> bool {
        if message.message != WM_KEYDOWN {
            return false;
        }
        match VIRTUAL_KEY(message.wParam.0 as u16) {
            // A repository is shown first. Only then, something can be added.
            VK_RETURN if message.hwnd == self.item(LINK) => match self.wanted() {
                Some(source) if Some(&source) != self.source.borrow().as_ref() => self.look(),
                Some(_) => self.command(self.default_button(), BN_CLICKED),
                None => self.command(SEARCH, BN_CLICKED),
            },
            VK_RETURN if message.hwnd == self.item(PREVIEWS) => self.view(),
            VK_F11 => self.toggle_full_screen(),
            VK_ESCAPE if self.full_screen.is_on() => self.toggle_full_screen(),
            _ => return false,
        }
        true
    }

    fn toggle_full_screen(&self) {
        self.full_screen.toggle(self.window);
        let text = if self.full_screen.is_on() { "Exit f&ull screen" } else { "F&ull screen (F11)" };
        set_text(self.item(FULL_SCREEN), text);
    }

    /// The repository in the text box, if it is one.
    fn wanted(&self) -> Option<Source> {
        Source::parse(&text_of(self.item(LINK))).ok()
    }

    fn command(&self, id: i32, code: u32) {
        match (id, code) {
            (LINK, EN_CHANGE) => {
                self.enable_buttons();
                let length = text_of(self.item(LINK)).chars().count();
                let is_typing = self.length.replace(length).abs_diff(length) == 1;
                self.look_after(if is_typing { WHILE_TYPING } else { AFTER_SELECTING });
            }
            (ADD, BN_CLICKED) => self.add_or_search(),
            (SEARCH, BN_CLICKED) => self.start_search(&text_of(self.item(LINK))),
            (FULL_SCREEN, BN_CLICKED) => self.toggle_full_screen(),
            (VISIT, BN_CLICKED) => {
                if let Some(source) = self.wanted() {
                    ui::open(&source.url());
                }
            }
            (VIEW, BN_CLICKED) => self.view(),
            (TO, CBN_SELCHANGE) => {
                if let Err(error) = self.app.set_destination(self.destination()) {
                    ui::show_error(Some(self.window), &error.to_string());
                }
                *self.said.borrow_mut() = None;
                self.show_status();
            }
            (ADD_CHOSEN, BN_CLICKED) => self.add_chosen(),
            (STOP, BN_CLICKED) => {
                self.focus(PREVIEWS);
                (self.stop)();
            }
            (CANCEL, BN_CLICKED) => self.done.set(true),
            _ => {}
        }
    }

    fn notify(&self, lparam: LPARAM) -> isize {
        // SAFETY: this and the casts below follow the documentation of each notification.
        let header = unsafe { &*(lparam.0 as *const NMHDR) };
        match (header.idFrom as i32, header.code) {
            (RESULTS, LVN_ITEMCHANGED) => self.take_selected(),
            (RESULTS, LVN_ITEMACTIVATE) => self.command(ADD, BN_CLICKED),
            // Perhaps to try again what didn't work.
            (RESULTS, NM_CLICK) => self.look_after(AFTER_SELECTING),
            (PREVIEWS, LVN_GETDISPINFOW) => {
                self.describe_item(unsafe { &mut (*(lparam.0 as *mut NMLVDISPINFOW)).item })
            }
            (PREVIEWS, LVN_GETINFOTIPW) => {
                let tip = unsafe { &*(lparam.0 as *const NMLVGETINFOTIPW) };
                if let Some(image) = self.image(tip.iItem) {
                    let text = format!("{}, {}", image.path, text::size(image.size));
                    unsafe { ui::copy_text(&text, tip.pszText, tip.cchTextMax) };
                }
            }
            (PREVIEWS, NM_CLICK) => {
                let click = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                if let Ok(index) = usize::try_from(click.iItem) {
                    self.toggle(index, ui::is_down(VK_SHIFT));
                }
            }
            (PREVIEWS, NM_DBLCLK) => {
                let click = unsafe { &*(lparam.0 as *const NMITEMACTIVATE) };
                if let Ok(index) = usize::try_from(click.iItem) {
                    // The first click has selected it, which wasn't meant.
                    self.toggle(index, false);
                    self.view();
                }
            }
            (PREVIEWS, LVN_KEYDOWN) => {
                let key = VIRTUAL_KEY(unsafe { &*(lparam.0 as *const NMLVKEYDOWN) }.wVKey);
                match (key, ui::list_focused(self.item(PREVIEWS))) {
                    (VK_SPACE, Some(index)) => self.toggle(index, ui::is_down(VK_SHIFT)),
                    (VK_A, _) if ui::is_down(VK_CONTROL) => self.toggle_all(),
                    _ => {}
                }
            }
            // Someone types a letter. The names can't be seen, so there is nothing to look for.
            (PREVIEWS, LVN_ODFINDITEMW) => return -1,
            (PREVIEWS, NM_CUSTOMDRAW) => {
                let draw = unsafe { &*(lparam.0 as *const NMLVCUSTOMDRAW) }.nmcd;
                match draw.dwDrawStage {
                    CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as isize,
                    CDDS_ITEMPREPAINT => {
                        self.draw_picture(draw.dwItemSpec, draw.hdc);
                        return CDRF_SKIPDEFAULT as isize;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        0
    }

    fn look_after(&self, milliseconds: u32) {
        // SAFETY: a timer of our own window.
        unsafe { SetTimer(Some(self.window), PAUSE, milliseconds, None) };
    }

    fn add_or_search(&self) {
        let link = text_of(self.item(LINK));
        match self.wanted() {
            Some(source) => {
                let listing = self.previews.borrow().get(&source.url()).and_then(|preview| preview.listing.clone());
                *self.wish.borrow_mut() = Some((link, listing));
                self.done.set(true);
            }
            None => self.start_search(&link),
        }
    }

    fn enable(&self, id: i32, on: bool) {
        // SAFETY: one of our controls.
        let _ = unsafe { EnableWindow(self.item(id), on) };
    }

    fn focus(&self, id: i32) {
        // SAFETY: one of our controls.
        let _ = unsafe { SetFocus(Some(self.item(id))) };
    }

    fn enable_buttons(&self) {
        let valid = self.wanted().is_some();
        self.enable(ADD, valid);
        self.enable(VISIT, valid);
    }

    fn start_search(&self, words: &str) {
        self.search.set(self.search.get() + 1);
        set_text(self.item(RESULTS_LABEL), "Searching GitHub...");
        let (app, tell, number, words) = (self.app, self.tell.clone(), self.search.get(), words.trim().to_string());
        thread::spawn(move || tell(News::Found(number, app.search(&words))));
    }

    fn take_news(&self) {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Found(number, result) if number == self.search.get() => self.show_results(result),
                News::Preview(link, result) => {
                    self.asked.borrow_mut().remove(&link);
                    let is_current = self.source.borrow().as_ref().is_some_and(|source| source.url() == link);
                    match result {
                        Ok(preview) => _ = self.previews.borrow_mut().insert(link, Rc::new(preview)),
                        Err(error) if is_current => *self.problem.borrow_mut() = Some(error),
                        Err(_) => {}
                    }
                    if is_current {
                        self.show_preview();
                    }
                }
                News::Thumbnail(thumbnail) => {
                    let Some(preview) = self.preview() else { continue };
                    let index = preview.images.iter().position(|image| image.sha == thumbnail.name);
                    if let (Some(_), Some(problem)) = (index, thumbnail.problem()) {
                        *self.problem.borrow_mut() = Some(problem.clone());
                        self.show_texts();
                    }
                    if let (true, Some(index)) = (self.thumbnails.store(thumbnail), index) {
                        self.redraw(index, index);
                    }
                }
                News::InRepository(ids) => {
                    self.in_repository.borrow_mut().extend(ids);
                    self.redraw_all();
                }
                News::Found(..) => {}
            }
        }
    }

    fn redraw(&self, first: usize, last: usize) {
        send(self.item(PREVIEWS), LVM_REDRAWITEMS, first, last as isize);
    }

    fn redraw_all(&self) {
        self.redraw(0, self.preview().map_or(0, |preview| preview.images.len().saturating_sub(1)));
    }

    fn show_results(&self, result: Result<Vec<Repo>, Error>) {
        let failed = result.is_err();
        let (repos, message) = match result {
            Ok(repos) if repos.is_empty() => (repos, "Nothing was found. Try other words.".into()),
            Ok(repos) => (repos, "Public wallpaper repositories, most popular first:".into()),
            Err(ref error) => (Vec::new(), error.to_string()),
        };
        if self.search_failed.replace(failed) != failed {
            self.layout();
        }
        set_text(self.item(RESULTS_LABEL), &message);
        let list = self.item(RESULTS);
        self.repos.borrow_mut().clear();
        send(list, LVM_DELETEALLITEMS, 0, 0);
        for repo in &repos {
            let (stars, size) = (text::grouped(repo.stars), text::size(repo.megabytes << 20));
            ui::list_add_row(list, &[&repo.name, &stars, &size]);
        }
        *self.repos.borrow_mut() = repos;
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

    /// Begins to show the wallpapers of the repository in the text box.
    fn look(&self) {
        // SAFETY: a timer of our own window.
        let _ = unsafe { KillTimer(Some(self.window), PAUSE) };
        let source = self.wanted();
        if source == *self.source.borrow() && self.problem.borrow().is_none() {
            return;
        }
        self.turn.fetch_add(1, Ordering::Relaxed);
        *self.source.borrow_mut() = source.clone();
        *self.problem.borrow_mut() = None;
        self.anchor.set(0);
        self.thumbnails.restart();
        if let (Some(source), None) = (source, self.preview()) {
            let link = source.url();
            if self.asked.borrow_mut().insert(link.clone()) {
                let (app, tell) = (self.app, self.tell.clone());
                thread::spawn(move || tell(News::Preview(link, app.preview(&source))));
            }
        }
        if !self.contact.is_busy.get() {
            *self.said.borrow_mut() = None;
        }
        self.show_preview();
    }

    /// What is known about the repository that is shown.
    fn preview(&self) -> Option<Rc<Preview>> {
        let link = self.source.borrow().as_ref()?.url();
        self.previews.borrow().get(&link).cloned()
    }

    fn image(&self, index: i32) -> Option<RemoteImage> {
        self.preview()?.images.get(usize::try_from(index).ok()?).cloned()
    }

    fn show_preview(&self) {
        self.show_texts();
        self.show_choice();
        self.arrange(self.preview().map_or(0, |preview| preview.images.len()), 0);
    }

    /// Says what is shown, or why nothing is.
    fn show_texts(&self) {
        let (source, preview) = (self.source.borrow().clone(), self.preview());
        let problem = self.problem.borrow().as_ref().map(Error::to_string);
        let (summary, about) = match (source, preview, problem) {
            (None, ..) => ("Select a repository to see its wallpapers".into(), String::new()),
            (Some(source), Some(preview), problem) => {
                let summary = preview.summary(self.app.settings().limit_mb);
                let about = problem.map(|problem| format!("Some pictures are missing. {problem}"));
                (format!("{}: {summary}", source.name()), about.unwrap_or_else(|| self.about(&source)))
            }
            (Some(source), None, Some(problem)) => (format!("No preview of {}", source.name()), problem),
            (Some(source), None, None) => (format!("Looking at {}...", source.name()), String::new()),
        };
        set_text(self.item(SUMMARY), &summary);
        set_text(self.item(ABOUT), &about);
    }

    /// What else there is to say about a repository.
    fn about(&self, source: &Source) -> String {
        let is_there = |collection: &Collection| collection.name().eq_ignore_ascii_case(&source.name());
        if self.app.settings().collections.iter().any(is_there) {
            return "This is one of your collections already.".into();
        }
        let name = format!("{}/{}", source.owner, source.repo);
        let repos = self.repos.borrow();
        let repo = repos.iter().find(|repo| repo.name.eq_ignore_ascii_case(&name));
        repo.map(|repo| repo.about.clone()).unwrap_or_default()
    }

    /// Tells the list what to show for one image.
    fn describe_item(&self, item: &mut LVITEMW) {
        let Some(image) = self.image(item.iItem) else { return };
        if item.mask.contains(LVIF_TEXT) {
            // Nobody sees this text, but a screen reader reads it.
            let mark = match (self.is_chosen(&image), self.is_own(&image)) {
                (true, _) => ", selected",
                (_, true) => ", already yours",
                _ => "",
            };
            // SAFETY: the list provides a buffer of this size.
            unsafe { ui::copy_text(&format!("{}{mark}", image.path), item.pszText, item.cchTextMax) };
        }
    }

    fn load_thumbnails(&self) {
        self.thumbnails_wanted.set(false);
        let Some(preview) = self.preview() else { return };
        let read = self.reader(&preview);
        let visible = &preview.images[ui::list_visible(self.item(PREVIEWS), preview.images.len())];
        let reader = |image: &RemoteImage| -> Reader {
            let (read, image) = (read.clone(), image.clone());
            Box::new(move || read(&image, &|| true))
        };
        self.thumbnails.show(visible.iter().map(|image| (image.sha.clone(), reader(image))).collect());
    }

    /// Loads images of the repository that is shown, for as long as it is and they are wanted.
    fn reader(&self, preview: &Preview) -> ReadImage {
        let (app, contents, turn) = (self.app, self.contents.clone(), self.turn.clone());
        let (number, source, commit) = (turn.load(Ordering::Relaxed), preview.source.clone(), preview.commit.clone());
        Arc::new(move |image, is_wanted| {
            let still = || turn.load(Ordering::Relaxed) == number && is_wanted();
            contents.get(&image.sha, || app.load(&source, &commit, image, &still))
        })
    }

    // --- Single wallpapers ---

    /// Selects a picture or takes that back. With `range`, all since the last click go along.
    fn toggle(&self, index: usize, range: bool) {
        let Some(preview) = self.preview().filter(|preview| index < preview.images.len()) else { return };
        let on = !self.is_chosen(&preview.images[index]);
        let anchor = self.anchor.replace(index);
        let (first, last) = if range { (anchor.min(index), anchor.max(index)) } else { (index, index) };
        self.choose(&preview.images[first..=last], on);
        self.redraw(first, last);
    }

    fn toggle_all(&self) {
        let Some(preview) = self.preview() else { return };
        let on = self.chosen_images(&preview).len() < preview.images.len();
        self.choose(&preview.images, on);
        self.redraw_all();
    }

    fn choose(&self, images: &[RemoteImage], on: bool) {
        for image in images {
            let mut chosen = self.chosen.borrow_mut();
            _ = if on { chosen.insert(image.sha.clone()) } else { chosen.remove(&image.sha) };
        }
        *self.said.borrow_mut() = None;
        self.show_choice();
    }

    /// The selected wallpapers of the repository that is shown.
    fn chosen_images(&self, preview: &Preview) -> Vec<RemoteImage> {
        preview.images.iter().filter(|image| self.is_chosen(image)).cloned().collect()
    }

    fn is_chosen(&self, image: &RemoteImage) -> bool {
        self.chosen.borrow().contains(&image.sha)
    }

    fn is_own(&self, image: &RemoteImage) -> bool {
        self.on_pc.borrow().contains(&image.sha) || self.in_repository.borrow().contains(&image.sha)
    }

    /// Finds out which wallpapers are in the user's own repository. Those needn't be on this PC.
    fn look_at_repository(&self) {
        let Some(repository) = self.app.settings().repository else { return };
        let (app, tell, whole) = (self.app, self.tell.clone(), Source { folder: String::new(), ..repository });
        thread::spawn(move || {
            // Without an answer, only some marks are missing.
            if let Ok(preview) = app.preview(&whole) {
                tell(News::InRepository(preview.images.into_iter().map(|image| image.sha).collect()));
            }
        });
    }

    fn default_button(&self) -> i32 {
        let is_any_chosen = self.preview().is_some_and(|preview| !self.chosen_images(&preview).is_empty());
        if is_any_chosen { ADD_CHOSEN } else { ADD }
    }

    /// Says how many are selected, and allows what can be done with them.
    fn show_choice(&self) {
        let preview = self.preview();
        let count = preview.as_ref().map_or(0, |preview| self.chosen_images(preview).len());
        let number = if count == 0 { String::new() } else { format!("{} ", text::grouped(count as u64)) };
        set_text(self.item(ADD_CHOSEN), &format!("Add {number}s&elected"));
        self.enable(ADD_CHOSEN, count > 0);
        self.enable(VIEW, preview.is_some_and(|preview| !preview.images.is_empty()));
        for id in [ADD_CHOSEN, ADD] {
            let style = if id == self.default_button() { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
            send(self.item(id), BM_SETSTYLE, style as usize, 1);
        }
        self.show_status();
    }

    fn show_stop(&self) {
        let show = if self.contact.is_busy.get() { SW_SHOWNA } else { SW_HIDE };
        // SAFETY: one of our controls.
        let _ = unsafe { ShowWindow(self.item(STOP), show) };
    }

    fn show_status(&self) {
        let text = match (self.said.borrow().clone(), self.preview()) {
            (Some(said), _) => said,
            (None, None) => String::new(),
            (None, Some(preview)) => {
                let images = self.chosen_images(&preview);
                let size = text::size(images.iter().map(|image| image.size).sum());
                let (count, they_go) =
                    (text::grouped(images.len() as u64), if images.len() == 1 { "It goes" } else { "They go" });
                let repository = self.app.settings().repository.map(|repository| repository.name());
                let repository = repository.unwrap_or("your repository".into());
                match (images.len(), self.destination()) {
                    (0, _) => "Click pictures to select them. Double-click one to see it in full size.".into(),
                    (_, Destination::Both) => {
                        format!("{count} selected, {size}. {they_go} to {repository} on GitHub and to this PC.")
                    }
                    (_, Destination::Pc) => {
                        format!("{count} selected, {size}. {they_go} to {MY_WALLPAPERS} on this PC.")
                    }
                    (_, Destination::Repository) => {
                        format!("{count} selected, {size}. {they_go} to {repository} on GitHub.")
                    }
                }
            }
        };
        set_text(self.item(STATUS), &text);
    }

    fn destination(&self) -> Destination {
        let index = send(self.item(TO), CB_GETCURSEL, 0, 0);
        usize::try_from(index).ok().and_then(|index| Destination::ALL.get(index).copied()).unwrap_or_default()
    }

    fn show_destination(&self, to: Destination) {
        let index = Destination::ALL.iter().position(|other| *other == to).unwrap_or(0);
        send(self.item(TO), CB_SETCURSEL, index, 0);
    }

    fn add_chosen(&self) {
        let Some(preview) = self.preview() else { return };
        let images = self.chosen_images(&preview);
        if images.is_empty() {
            return;
        }
        if self.app.github.key().is_none() {
            // Perhaps the repository has been connected with the command line in the meantime.
            self.app.sign_in();
        }
        let is_connected = self.app.settings().repository.is_some() && self.app.github.key().is_some();
        if self.destination().is_in_repository() && !is_connected {
            // The first time, the program has to know which repository that is.
            match connect::ask(self.window, self.app, true) {
                Answer::Connected => self.look_at_repository(),
                Answer::PcOnly => {
                    self.show_destination(Destination::Pc);
                    self.command(TO, CBN_SELCHANGE);
                }
                Answer::Nothing => return,
            }
        }
        // The button is about to be disabled.
        self.focus(PREVIEWS);
        self.choose(&images, false);
        self.redraw_all();
        let (source, commit) = (preview.source.clone(), preview.commit.clone());
        (self.begin)(Choice { source, commit, images, to: self.destination() }, self.contents.clone());
    }

    /// What couldn't be added is selected again for another attempt.
    fn finish_choice(&self) {
        self.chosen.borrow_mut().extend(self.contact.missing.take());
        let on_pc = self.app.own_ids();
        *self.on_pc.borrow_mut() = on_pc;
        self.look_at_repository();
        self.show_choice();
        self.redraw_all();
    }

    /// Draws a picture, whether it is selected, and whether the user has it already.
    fn draw_picture(&self, index: usize, canvas: HDC) {
        let Some(image) = self.image(index as i32) else { return };
        let (is_chosen, is_own) = (self.is_chosen(&image), self.is_own(&image));
        let list = self.item(PREVIEWS);
        let has_keyboard = ui::shows_focus(list) && ui::list_focused(list) == Some(index);
        let mut place = RECT { left: LVIR_ICON as i32, ..Default::default() };
        send(list, LVM_GETITEMRECT, index, &raw mut place as isize);
        let (width, height) = self.thumbnails.size();
        let (left, top) = ((place.left + place.right - width) / 2, (place.top + place.bottom - height) / 2);
        let picture = RECT { left, top, right: left + width, bottom: top + height };
        let scaled = |length| self.scaled(length);

        let thumbnail = self.thumbnails.place(&image.sha);
        self.thumbnails.draw(thumbnail.unwrap_or(0), canvas, left, top);
        if thumbnail.is_none() && !self.thumbnails_wanted.replace(true) {
            // Once the list has been painted, load everything that is missing in one go.
            // SAFETY: a message without pointers to our own window.
            let _ = unsafe { PostMessageW(Some(self.window), LOAD_THUMBNAILS, WPARAM(0), LPARAM(0)) };
        }
        // SAFETY: plain drawing on the canvas of the notification; what is selected into it is
        // taken out again.
        unsafe {
            let (back, text) =
                if is_chosen { (COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT) } else { (COLOR_WINDOW, COLOR_WINDOWTEXT) };
            let mut frame = picture;
            // From the outside to the inside. Black in white can be seen on any picture.
            for (is_there, wide, color) in
                [(is_chosen, 4, back), (has_keyboard, 2, COLOR_WINDOWTEXT), (has_keyboard, 2, COLOR_WINDOW)]
            {
                for _ in 0..if is_there { scaled(wide) } else { 0 } {
                    FrameRect(canvas, &frame, GetSysColorBrush(color));
                    let _ = InflateRect(&mut frame, -1, -1);
                }
            }
            let tick = RECT {
                left: left + scaled(10),
                top: top + scaled(10),
                right: left + scaled(32),
                bottom: top + scaled(32),
            };
            FillRect(canvas, &tick, GetSysColorBrush(back));
            FrameRect(canvas, &tick, GetSysColorBrush(text));
            if is_chosen {
                let pen = CreatePen(PS_SOLID, scaled(3), COLORREF(GetSysColor(text)));
                let old = SelectObject(canvas, pen.into());
                let point = |x, y| POINT { x: tick.left + scaled(x), y: tick.top + scaled(y) };
                let _ = Polyline(canvas, &[point(5, 11), point(9, 15), point(17, 6)]);
                SelectObject(canvas, old);
                let _ = DeleteObject(pen.into());
            }
            if is_own {
                let mut label = ui::wide(" You have this one ");
                label.pop();
                let old = SelectObject(canvas, self.fonts.borrow().normal.into());
                let mut area = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                DrawTextW(canvas, &mut label, &mut area, DT_SINGLELINE | DT_CALCRECT);
                let (wide, high) = (area.right, area.bottom + scaled(6));
                area = RECT {
                    left,
                    top: picture.bottom - high,
                    right: (left + wide).min(picture.right),
                    bottom: picture.bottom,
                };
                FillRect(canvas, &area, GetSysColorBrush(COLOR_WINDOW));
                SetTextColor(canvas, COLORREF(GetSysColor(COLOR_WINDOWTEXT)));
                SetBkMode(canvas, TRANSPARENT);
                DrawTextW(canvas, &mut label, &mut area, DT_SINGLELINE | DT_VCENTER);
                SelectObject(canvas, old);
            }
        }
    }

    /// Shows one picture across the whole screen, and from there the others.
    fn view(&self) {
        let Some(preview) = self.preview().filter(|preview| !preview.images.is_empty()) else { return };
        let list = self.item(PREVIEWS);
        let read = self.reader(&preview);
        let images: Arc<[RemoteImage]> = preview.images.as_slice().into();
        let items = images.iter().map(|image| Item { name: image.path.clone(), bytes: image.size }).collect();
        let load = Arc::new(move |index: usize, still: &dyn Fn() -> bool| read(&images[index], still));
        let start = ui::list_focused(list).unwrap_or_else(|| ui::list_visible(list, preview.images.len()).start);
        // What has just been typed waits until the gallery is closed, which shows this repository.
        // SAFETY: a timer of our own window.
        let is_waiting = unsafe { KillTimer(Some(self.window), PAUSE) }.is_ok();
        let last = gallery::show(self.window, items, start, load, self);
        if is_waiting {
            self.look_after(AFTER_SELECTING);
        }
        send(list, LVM_ENSUREVISIBLE, last, 0);
        ui::list_set_state(list, last, SELECTION, SELECTION);
        self.focus(PREVIEWS);
    }
}

/// What a selected picture has. There is only one at a time; it is where the keyboard is.
const SELECTION: u32 = LVIS_SELECTED.0 | LVIS_FOCUSED.0;

/// Loads an image, on whatever thread.
type ReadImage = Arc<dyn Fn(&RemoteImage, &dyn Fn() -> bool) -> Result<Arc<Vec<u8>>, Error> + Send + Sync>;

impl gallery::Use for Browser<'_> {
    fn button(&self, index: usize) -> &'static str {
        if self.image(index as i32).is_some_and(|image| self.is_chosen(&image)) { "&Deselect" } else { "&Select" }
    }

    fn note(&self, index: usize) -> &'static str {
        let Some(image) = self.image(index as i32) else { return "" };
        match (self.is_chosen(&image), self.is_own(&image)) {
            (true, _) => "selected",
            (_, true) => "you have this one",
            _ => "",
        }
    }

    fn act(&self, index: usize, _: HWND) {
        self.toggle(index, false);
    }
}
