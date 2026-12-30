//! Asks for a repository. Helps to find one on GitHub and shows what is in it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use wallpaper_manager::app::App;
use wallpaper_manager::github::{Listing, RemoteImage, Repo};
use wallpaper_manager::preview::Preview;
use wallpaper_manager::source::Source;
use wallpaper_manager::store::Collection;
use wallpaper_manager::{Error, text};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::System::SystemServices::{SS_ENDELLIPSIS, SS_NOPREFIX};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::thumbnails::{Reader, Thumbnail, Thumbnails};
use crate::ui::{self, Fonts, Handler, send, set_text, text_of};

/// Another thread has found something out.
const NEWS: u32 = WM_APP + 2;
/// Thumbnails are missing.
const LOAD_THUMBNAILS: u32 = WM_APP + 3;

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

/// The size of the pictures, and the widths of the columns with the repositories, their stars and
/// their size, in units of 1/96 inch.
const PICTURE: (i32, i32) = (176, 99);
const COLUMNS: [i32; 3] = [212, 54, 62];

enum News {
    /// The results of the search with this number.
    Found(u32, Result<Vec<Repo>, Error>),
    /// What the repository with this link has.
    Preview(String, Result<Preview, Error>),
    Thumbnail(Thumbnail),
}

/// The link or name of a repository, and what it has if that is known.
pub type Answer = (String, Option<Listing>);

struct Dialog {
    app: &'static App<'static>,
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
    thumbnails: Thumbnails,
    thumbnails_wanted: Cell<bool>,
    answer: RefCell<Option<Answer>>,
    done: Cell<bool>,
}

/// Returns None if the user changes their mind.
pub fn ask(owner: HWND, app: &'static App<'static>, link: &str) -> Option<Answer> {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let title = w!("Add wallpapers from GitHub");
    let window = ui::create_window::<Dialog>(w!("WallpaperManagerAdd"), title, style, Some(owner)).ok()?;
    let (sender, news) = channel();
    let address = window.0 as isize;
    let tell: Arc<dyn Fn(News) + Send + Sync> = Arc::new(move |news| {
        let _ = sender.send(news);
        // SAFETY: a message without pointers. The dialog may be gone, which is fine.
        let _ = unsafe { PostMessageW(Some(HWND(address as *mut _)), NEWS, WPARAM(0), LPARAM(0)) };
    });
    let deliver = tell.clone();
    // SAFETY: plain query.
    let dpi = unsafe { GetDpiForWindow(owner) };
    let dialog = Dialog {
        app,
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
        // As many as download a collection.
        thumbnails: Thumbnails::new(4, move |thumbnail| deliver(News::Thumbnail(thumbnail))),
        thumbnails_wanted: Cell::new(false),
        answer: RefCell::default(),
        done: Cell::new(false),
    };
    // SAFETY: the owner outlives this function, which also ends the dialog.
    unsafe {
        dialog.create_controls();
        dialog.find_place(owner);
        dialog.dress();
        dialog.layout();
        // Only now does the text box have its size. Before that, it would show the end of the text.
        set_text(dialog.item(LINK), link);
        send(dialog.item(LINK), EM_SETSEL, 0, -1);
        dialog.enable_buttons();
        ui::set_handler(window, &dialog);
        dialog.start_search("");
        dialog.look();
        dialog.show_preview();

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
        dialog.turn.fetch_add(1, Ordering::Relaxed);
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
            WM_NOTIFY => self.notify(lparam),
            WM_TIMER => self.look(),
            NEWS => self.take_news(),
            LOAD_THUMBNAILS => self.load_thumbnails(),
            WM_DPICHANGED => {
                self.dpi.set(wparam.0 as u32 & 0xFFFF);
                self.dress();
                // SAFETY: the message suggests a new place for the window.
                unsafe {
                    let RECT { left, top, right, bottom } = *(lparam.0 as *const RECT);
                    let _ = MoveWindow(self.window, left, top, right - left, bottom - top, true);
                }
                self.layout();
            }
            WM_CLOSE => self.done.set(true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Dialog {
    fn create_controls(&self) {
        const STATIC: PCWSTR = w!("Static");
        const BUTTON: PCWSTR = w!("Button");
        const LIST: PCWSTR = w!("SysListView32");
        let none = PCWSTR::null();
        let tab = WS_TABSTOP.0;
        let list = tab | WS_BORDER.0 | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
        let explanation = w!("&Link of a GitHub repository or of a folder in it, or words to search for:");
        // In the order of the Tab key. A label right before a list also names it for screen
        // readers.
        for (id, class, text, style) in [
            (LABEL, STATIC, explanation, 0),
            (LINK, w!("Edit"), none, tab | WS_BORDER.0 | ES_AUTOHSCROLL as u32),
            (SEARCH, BUTTON, w!("&Search"), tab),
            (RESULTS_LABEL, STATIC, none, SS_NOPREFIX.0),
            (RESULTS, LIST, none, list | LVS_REPORT | LVS_NOSORTHEADER),
            (ABOUT, STATIC, none, SS_NOPREFIX.0),
            (SUMMARY, STATIC, none, SS_ENDELLIPSIS.0 | SS_NOPREFIX.0),
            (PREVIEWS, LIST, none, list | LVS_ICON | LVS_AUTOARRANGE | LVS_OWNERDATA),
            (VISIT, BUTTON, w!("&View on GitHub"), tab),
            (ADD, BUTTON, w!("&Add"), tab | BS_DEFPUSHBUTTON as u32),
            (CANCEL, BUTTON, w!("Cancel"), tab),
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
    }

    fn scaled(&self, length: i32) -> i32 {
        length * self.dpi.get() as i32 / 96
    }

    /// Puts the dialog over its owner, all within the screen.
    fn find_place(&self, owner: HWND) {
        let RECT { left, top, right, bottom } = ui::monitor_of(owner).rcWork;
        let mut size = RECT { right: self.scaled(968), bottom: self.scaled(486), ..Default::default() };
        let mut over = RECT::default();
        // SAFETY: plain calls with our own windows.
        unsafe {
            let style = WINDOW_STYLE(GetWindowLongPtrW(self.window, GWL_STYLE) as u32);
            let _ = AdjustWindowRectExForDpi(&mut size, style, false, Default::default(), self.dpi.get());
            let _ = GetWindowRect(owner, &mut over);
        }
        let (width, height) = ((size.right - size.left).min(right - left), (size.bottom - size.top).min(bottom - top));
        let x = ((over.left + over.right - width) / 2).min(right - width).max(left);
        let y = ((over.top + over.bottom - height) / 2).min(bottom - height).max(top);
        // SAFETY: as above.
        let _ = unsafe { MoveWindow(self.window, x, y, width, height, false) };
    }

    /// Fonts, columns and pictures of the right size for the screen the dialog is on.
    fn dress(&self) {
        let fonts = Fonts::new(self.dpi.get());
        fonts.apply(self.window, &[SUMMARY]);
        drop(self.fonts.replace(fonts));
        for (column, width) in COLUMNS.into_iter().enumerate() {
            send(self.item(RESULTS), LVM_SETCOLUMNWIDTH, column, self.scaled(width) as isize);
        }
        let (width, height) = (self.scaled(PICTURE.0), self.scaled(PICTURE.1));
        let images = self.thumbnails.resize(width, height);
        let old = send(self.item(PREVIEWS), LVM_SETIMAGELIST, LVSIL_NORMAL as usize, images.0);
        // SAFETY: nobody uses the old list any more.
        let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
        let (x, y) = (width + self.scaled(8), height + self.scaled(8));
        send(self.item(PREVIEWS), LVM_SETICONSPACING, 0, (y << 16 | x) as isize);
    }

    fn layout(&self) {
        let mut area = RECT::default();
        // SAFETY: plain query.
        let _ = unsafe { GetClientRect(self.window, &mut area) };
        // From here on in units of 1/96 inch, whatever the screen.
        let units = |pixels: i32| pixels * 96 / self.dpi.get() as i32;
        let (width, height) = (units(area.right), units(area.bottom));
        let buttons = height - 12 - 26;
        let list_height = buttons - 10 - 94;
        let x = 12 + 352 + 12;
        let rest = width - x - 12;
        // What goes wrong takes more words.
        let label = if self.search_failed.get() { (62, 32) } else { (72, 18) };
        for (id, x, y, w, h) in [
            (LABEL, 12, 12, width - 24, 18),
            (LINK, 12, 34, width - 24 - 94, 24),
            (SEARCH, width - 98, 33, 86, 26),
            (RESULTS_LABEL, 12, label.0, 352, label.1),
            (RESULTS, 12, 94, 352, list_height),
            (SUMMARY, x, 72, rest, 18),
            (PREVIEWS, x, 94, rest, list_height - 38),
            (ABOUT, x, buttons - 10 - 32, rest, 32),
            (VISIT, 12, buttons, 120, 26),
            (ADD, width - 192, buttons, 86, 26),
            (CANCEL, width - 98, buttons, 86, 26),
        ] {
            let (x, y, w, h) = (self.scaled(x), self.scaled(y), self.scaled(w), self.scaled(h));
            // Without copying pixels that may already belong to another control.
            let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS;
            // SAFETY: moves one of our controls.
            let _ = unsafe { SetWindowPos(self.item(id), None, x, y, w, h, flags) };
        }
    }

    fn item(&self, id: i32) -> HWND {
        // SAFETY: every id was given to a control.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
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
            (VISIT, BN_CLICKED) => {
                if let Some(source) = self.wanted() {
                    ui::open(&source.url());
                }
            }
            (CANCEL, BN_CLICKED) => self.done.set(true),
            _ => {}
        }
    }

    fn notify(&self, lparam: LPARAM) {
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
            _ => {}
        }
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
                *self.answer.borrow_mut() = Some((link, listing));
                self.done.set(true);
            }
            None => self.start_search(&link),
        }
    }

    fn enable_buttons(&self) {
        let valid = self.wanted().is_some();
        for id in [ADD, VISIT] {
            // SAFETY: one of our controls.
            let _ = unsafe { EnableWindow(self.item(id), valid) };
        }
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
                        send(self.item(PREVIEWS), LVM_REDRAWITEMS, index, index as isize);
                    }
                }
                News::Found(..) => {}
            }
        }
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
        self.thumbnails.restart();
        if let (Some(source), None) = (source, self.preview()) {
            let link = source.url();
            if self.asked.borrow_mut().insert(link.clone()) {
                let (app, tell) = (self.app, self.tell.clone());
                thread::spawn(move || tell(News::Preview(link, app.preview(&source))));
            }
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
        let (list, count) = (self.item(PREVIEWS), self.preview().map_or(0, |preview| preview.images.len()));
        // Windows is done after the first message. Wine has to be told to arrange the pictures and
        // to look again.
        send(list, LVM_SETITEMCOUNT, count, 0);
        send(list, LVM_ARRANGE, LVA_DEFAULT as usize, 0);
        send(list, LVM_SETITEMCOUNT, count, 0);
        send(list, LVM_ENSUREVISIBLE, 0, 0);
        // SAFETY: one of our controls.
        let _ = unsafe { InvalidateRect(Some(list), None, true) };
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
            // SAFETY: the list provides a buffer of this size.
            unsafe { ui::copy_text(&image.path, item.pszText, item.cchTextMax) };
        }
        if item.mask.contains(LVIF_IMAGE) {
            let place = self.thumbnails.place(&image.sha);
            item.iImage = place.unwrap_or(0);
            if place.is_none() && !self.thumbnails_wanted.replace(true) {
                // Once the list has been painted, load everything that is missing in one go.
                // SAFETY: a message without pointers to our own window.
                let _ = unsafe { PostMessageW(Some(self.window), LOAD_THUMBNAILS, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    fn load_thumbnails(&self) {
        self.thumbnails_wanted.set(false);
        let Some(preview) = self.preview() else { return };
        let number = self.turn.load(Ordering::Relaxed);
        let reader = |image: &RemoteImage| -> Reader {
            let (app, turn, image) = (self.app, self.turn.clone(), image.clone());
            let (source, commit) = (preview.source.clone(), preview.commit.clone());
            Box::new(move || app.load(&source, &commit, &image, &|| turn.load(Ordering::Relaxed) == number))
        };
        let visible = &preview.images[ui::list_visible(self.item(PREVIEWS), preview.images.len())];
        self.thumbnails.show(visible.iter().map(|image| (image.sha.clone(), reader(image))).collect());
    }
}
