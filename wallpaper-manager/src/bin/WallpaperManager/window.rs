//! The main window: the collections, their wallpapers, and the settings.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use std::{fs, thread};

use wallpaper_manager::app::App;
use wallpaper_manager::github::RemoteImage;
use wallpaper_manager::own::Choice;
use wallpaper_manager::source::Source;
use wallpaper_manager::store::{Collection, Mode};
use wallpaper_manager::sync::{Event, Report};
use wallpaper_manager::win::{CHANGED, WINDOW_CLASS};
use wallpaper_manager::{Error, text};
use windows::Win32::Foundation::*;
use windows::Win32::System::SystemServices::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_DELETE, VK_F5};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::gallery::{self, Item};
use crate::thumbnails::{Contents, Reader, Thumbnail, Thumbnails};
use crate::ui::{self, Claim, Fonts, Handler, Layout, send, set_text};
use crate::{browse, connect};

/// Another thread has sent an update.
const UPDATE: u32 = WM_APP + 2;
/// Thumbnails are missing.
const LOAD_THUMBNAILS: u32 = WM_APP + 3;

const COLLECTIONS_HEADING: i32 = 100;
const COLLECTIONS: i32 = 101;
const ADD: i32 = 102;
const REFRESH: i32 = 103;
const REMOVE: i32 = 104;
const WALLPAPERS_HEADING: i32 = 110;
const WALLPAPERS: i32 = 111;
const SHOW: i32 = 112;
const VIEW: i32 = 113;
const OPEN_FOLDER: i32 = 114;
const LINE: i32 = 120;
const SLIDESHOW_HEADING: i32 = 121;
const TOGGLE: i32 = 122;
const PREVIOUS: i32 = 123;
const NEXT: i32 = 124;
const INTERVAL_LABEL: i32 = 125;
const INTERVAL: i32 = 126;
const NEXT_CHANGE: i32 = 127;
const DISPLAY_HEADING: i32 = 130;
const MODE: i32 = 131;
const SETTINGS_HEADING: i32 = 140;
const STARTUP: i32 = 141;
const LIMIT_LABEL: i32 = 142;
const LIMIT: i32 = 143;
const CHANGE_FOLDER: i32 = 144;
const FOLDER: i32 = 145;
const REPOSITORY: i32 = 146;
const REPOSITORY_NAME: i32 = 147;
const STATUS: i32 = 150;
const STOP: i32 = 151;

const HEADINGS: [i32; 5] =
    [COLLECTIONS_HEADING, WALLPAPERS_HEADING, SLIDESHOW_HEADING, DISPLAY_HEADING, SETTINGS_HEADING];

/// What a selected row of a list has.
const SELECTION: u32 = LVIS_SELECTED.0 | LVIS_FOCUSED.0;

/// What the drop-down lists offer. Other values set with the command line are added when needed.
const INTERVALS: [u32; 10] = [1, 5, 10, 15, 30, 60, 120, 360, 720, 1440];
const LIMITS: [u32; 6] = [250, 500, 1024, 2048, 5120, 10240];

struct Main {
    app: &'static App<'static>,
    window: HWND,
    claim: RefCell<Option<Claim>>,
    fonts: RefCell<Fonts>,
    dpi: Cell<u32>,
    /// The collections as listed.
    rows: RefCell<Vec<Row>>,
    /// The collection whose wallpapers are shown.
    open: RefCell<Option<Collection>>,
    /// Its wallpapers, named the way the slideshow does.
    images: RefCell<Vec<String>>,
    thumbnails: Thumbnails,
    thumbnails_wanted: Cell<bool>,
    jobs: RefCell<Option<Sender<(Job, Stop)>>>,
    /// Jobs that haven't finished.
    pending: Cell<usize>,
    /// What all of them are given. After a stop, later ones get another one.
    stop: RefCell<Stop>,
    updates: Receiver<Update>,
    last_look: Cell<Option<Instant>>,
    /// Set while the lists are filled, when their notifications don't come from the user.
    filling: Cell<bool>,
    last_link: RefCell<String>,
    /// The window for browsing, while it is open.
    browser: browse::Contact,
}

#[derive(PartialEq)]
struct Row {
    collection: Collection,
    count: usize,
}

impl Row {
    /// How many wallpapers there are, and of how many if some haven't been downloaded.
    fn number(&self) -> String {
        let (count, total) = (self.count as u64, self.collection.total as u64);
        if count < total {
            format!("{} of {}", text::grouped(count), text::grouped(total))
        } else {
            text::grouped(count)
        }
    }
}

/// Ends a job once it is true.
type Stop = Arc<AtomicBool>;

/// What takes too long for the window to wait. One is done after the other.
enum Job {
    Add(browse::Wish),
    /// Single wallpapers, what has been loaded already, and the window for browsing that they come
    /// from.
    Pick(Choice, Arc<Contents>, isize),
    Refresh(Collection),
    Move(PathBuf),
}

enum Update {
    Thumbnail(Thumbnail),
    Progress(String),
    /// The end of a job. Errors are important if the user would otherwise wonder what happened.
    Done {
        result: std::result::Result<String, Error>,
        important: bool,
        /// Whether images have been downloaded, possibly in place of others.
        news: bool,
        /// The link that has been added, if that was it.
        added: Option<String>,
        /// The window from which single wallpapers were to be added, and the ids of those that
        /// couldn't be, if that was it.
        picked: Option<(isize, Vec<String>)>,
    },
}

pub fn run(app: &'static App<'static>) -> Result<()> {
    let Some(claim) = Claim::new(w!(r"Local\WallpaperManagerWindow")) else {
        // SAFETY: plain calls; the other window may be closing, which is fine.
        unsafe {
            if let Ok(window) = FindWindowW(WINDOW_CLASS, PCWSTR::null()) {
                if IsIconic(window).as_bool() {
                    let _ = ShowWindow(window, SW_RESTORE);
                }
                let _ = SetForegroundWindow(window);
            }
        }
        return Ok(());
    };
    let window = ui::create_window::<Main>(WINDOW_CLASS, ui::TITLE, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, None)?;
    create_controls(window);

    let (tell, updates) = channel();
    let address = window.0 as isize;
    let tell = move |update| {
        let _ = tell.send(update);
        // SAFETY: a message without pointers. If the window is gone, nobody needs to know.
        let _ = unsafe { PostMessageW(Some(HWND(address as *mut _)), UPDATE, WPARAM(0), LPARAM(0)) };
    };
    let (jobs, queue) = channel();
    let worker = thread::spawn({
        let tell = tell.clone();
        move || work(app, queue, tell)
    });

    // SAFETY: the window exists.
    let dpi = unsafe { GetDpiForWindow(window) };
    let main = Main {
        app,
        window,
        claim: RefCell::new(Some(claim)),
        fonts: RefCell::new(Fonts::new(dpi)),
        dpi: Cell::new(dpi),
        rows: RefCell::default(),
        open: RefCell::default(),
        images: RefCell::default(),
        // Two are enough to fill the window quickly without slowing down anything else.
        thumbnails: Thumbnails::new(2, move |thumbnail| tell(Update::Thumbnail(thumbnail))),
        thumbnails_wanted: Cell::new(false),
        jobs: RefCell::new(Some(jobs)),
        pending: Cell::new(0),
        stop: RefCell::default(),
        updates,
        last_look: Cell::new(None),
        filling: Cell::new(false),
        last_link: RefCell::default(),
        browser: browse::Contact::default(),
    };
    app.sign_in();
    ui::set_handler(window, &main);
    main.start();
    ui::run_messages(Some(window));

    // A download goes on without the window. `Main` is gone by now except for its queue.
    let _ = worker.join();
    Ok(())
}

fn work(app: &App, queue: Receiver<(Job, Stop)>, tell: impl Fn(Update) + Sync) {
    for (job, stop) in queue {
        let cancel = &*stop;
        let name = match &job {
            Job::Add((link, _)) => Source::parse(link).map_or(link.clone(), |source| source.name()),
            Job::Pick(choice, ..) => choice.source.name(),
            Job::Refresh(collection) => collection.name(),
            Job::Move(folder) => folder.display().to_string(),
        };
        let verb = if matches!(job, Job::Pick(..)) { "Adding wallpapers from" } else { "Downloading" };
        let on_event = |event| {
            let text = match event {
                Event::Progress { done, to_download, bytes } => {
                    format!("{verb} {name}: {done} of {to_download} ({})", text::size(bytes))
                }
                Event::Break { minutes } => text::a_break(minutes),
                Event::Found { .. } => return,
            };
            tell(Update::Progress(text));
        };
        let important = !matches!(job, Job::Refresh(_));
        let news = Cell::new(false);
        let report = |report: Report| {
            news.set(report.downloaded > 0);
            let text = format!("{name}: {}", text::report(&report, app.settings().limit_mb));
            if report.error.is_some() { Err(Error::new(text)) } else { Ok(text) }
        };
        let mut added = None;
        let mut picked = None;
        if let Job::Pick(choice, _, window) = &job {
            picked = Some((*window, choice.images.iter().map(|image| image.sha.clone()).collect::<Vec<_>>()));
        }
        let result = if cancel.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            tell(Update::Progress(format!("Looking at {name}...")));
            match job {
                Job::Add((link, known)) => {
                    let result = app.add(&link, known, &on_event, cancel);
                    added = result.is_ok().then_some(link);
                    result.and_then(|(_, result)| report(result))
                }
                Job::Pick(choice, contents, _) => {
                    let known = |image: &RemoteImage| contents.find(&image.sha);
                    app.add_choice(&choice, &known, &on_event, cancel).and_then(|added| {
                        news.set(true);
                        if let Some((_, missing)) = &mut picked {
                            let arrived: HashSet<_> = added.arrived.iter().collect();
                            missing.retain(|id| !arrived.contains(id));
                        }
                        match (&added.error, &added.end) {
                            (None, None | Some(Error::Cancelled)) => Ok(added.text()),
                            _ => Err(Error::new(added.text())),
                        }
                    })
                }
                Job::Refresh(collection) => app.refresh(&collection, &on_event, cancel).and_then(report),
                Job::Move(folder) => {
                    app.set_folder(&folder, cancel).map(|()| format!("Wallpapers are now kept in {name}"))
                }
            }
        };
        tell(Update::Done { result, important, news: news.get(), added, picked });
    }
}

fn create_controls(window: HWND) {
    const STATIC: PCWSTR = w!("Static");
    const BUTTON: PCWSTR = w!("Button");
    const COMBO: PCWSTR = w!("ComboBox");
    const LIST: PCWSTR = w!("SysListView32");
    let none = PCWSTR::null();
    let label = SS_CENTERIMAGE.0 | SS_ENDELLIPSIS.0;
    let tab = WS_TABSTOP.0;
    let combo = tab | CBS_DROPDOWNLIST as u32 | WS_VSCROLL.0;
    let list = tab | WS_BORDER.0 | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
    // A label right before a list or box also names it for screen readers.
    for (id, class, text, style) in [
        (COLLECTIONS_HEADING, STATIC, w!("Collections"), label),
        (COLLECTIONS, LIST, none, list | LVS_REPORT | LVS_NOCOLUMNHEADER),
        (ADD, BUTTON, w!("&Add..."), tab),
        (REFRESH, BUTTON, w!("&Refresh"), tab),
        (REMOVE, BUTTON, w!("Re&move"), tab),
        (WALLPAPERS_HEADING, STATIC, w!("Wallpapers"), label | SS_NOPREFIX.0),
        (WALLPAPERS, LIST, none, list | LVS_ICON | LVS_AUTOARRANGE | LVS_OWNERDATA),
        (SHOW, BUTTON, w!("&Set as wallpaper"), tab),
        (VIEW, BUTTON, w!("Full si&ze"), tab),
        (OPEN_FOLDER, BUTTON, w!("&Open folder"), tab),
        (LINE, STATIC, none, SS_ETCHEDHORZ.0),
        (SLIDESHOW_HEADING, STATIC, w!("Slideshow"), label),
        (TOGGLE, BUTTON, w!("&Pause"), tab),
        (PREVIOUS, BUTTON, w!("Prev&ious"), tab),
        (NEXT, BUTTON, w!("&Next"), tab),
        (INTERVAL_LABEL, STATIC, w!("Change &every"), label),
        (INTERVAL, COMBO, none, combo),
        (NEXT_CHANGE, STATIC, none, label | SS_NOPREFIX.0),
        (DISPLAY_HEADING, STATIC, w!("&Display"), label),
        (MODE, COMBO, none, combo),
        (SETTINGS_HEADING, STATIC, w!("Settings"), label),
        (STARTUP, BUTTON, w!("Start with &Windows"), tab | BS_AUTOCHECKBOX as u32),
        (LIMIT_LABEL, STATIC, w!("&Limit per collection"), label),
        (LIMIT, COMBO, none, combo),
        (CHANGE_FOLDER, BUTTON, w!("Change &folder..."), tab),
        (FOLDER, STATIC, none, SS_CENTERIMAGE.0 | SS_PATHELLIPSIS.0 | SS_NOPREFIX.0),
        (REPOSITORY, BUTTON, w!("My repositor&y..."), tab),
        (REPOSITORY_NAME, STATIC, none, label | SS_NOPREFIX.0),
        (STATUS, STATIC, none, label | SS_NOPREFIX.0),
        (STOP, BUTTON, w!("S&top"), tab),
    ] {
        ui::add_control(window, id, class, text, style);
    }
}

impl Handler for Main {
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            WM_SIZE if wparam.0 != SIZE_MINIMIZED as usize => self.layout(),
            WM_COMMAND => self.command((wparam.0 & 0xFFFF) as i32, (wparam.0 >> 16) as u32),
            WM_NOTIFY => return Some(self.notify(lparam)),
            CHANGED => self.reload(),
            UPDATE => self.take_updates(),
            LOAD_THUMBNAILS => self.load_thumbnails(),
            WM_GETMINMAXINFO => {
                // SAFETY: that is what this message comes with.
                let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                let RECT { left, top, right, bottom } = self.work_area();
                let (width, height) = (self.scaled(800).min(right - left), self.scaled(500).min(bottom - top));
                info.ptMinTrackSize = POINT { x: width, y: height };
            }
            WM_DPICHANGED => {
                self.dpi.set(wparam.0 as u32 & 0xFFFF);
                self.dress();
                // SAFETY: the message suggests a new place for the window.
                unsafe {
                    let RECT { left, top, right, bottom } = *(lparam.0 as *const RECT);
                    let _ = MoveWindow(self.window, left, top, right - left, bottom - top, true);
                }
            }
            WM_SYSCOLORCHANGE => {
                ui::pass_on(self.window, message);
                self.dress();
            }
            WM_DESTROY => {
                // Lets the window be opened again even if a download is still going on.
                drop(self.claim.take());
                drop(self.jobs.take());
                // SAFETY: ends the message loop.
                unsafe { PostQuitMessage(0) };
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Main {
    /// Prepares the window and shows it.
    fn start(&self) {
        for (list, extra) in [(COLLECTIONS, LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT), (WALLPAPERS, LVS_EX_INFOTIP)] {
            let (list, style) = (self.item(list), extra | LVS_EX_DOUBLEBUFFER | LVS_EX_LABELTIP);
            send(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, style as isize);
            // SAFETY: gives the list the look it has in Explorer.
            let _ = unsafe { SetWindowTheme(list, w!("Explorer"), PCWSTR::null()) };
        }
        let collections = self.item(COLLECTIONS);
        ui::list_add_column(collections, 0, LVCFMT_LEFT, w!("Collection"));
        ui::list_add_column(collections, 1, LVCFMT_RIGHT, w!("Wallpapers"));
        self.dress();
        self.set_busy();
        self.reload();
        ui::hide_cues(self.window);
        // SAFETY: plain calls with our own window.
        unsafe {
            // In the middle of the screen, and no larger than the space above the taskbar.
            let RECT { left, top, right, bottom } = self.work_area();
            let (width, height) = (self.scaled(920).min(right - left), self.scaled(640).min(bottom - top));
            let (x, y) = ((left + right - width) / 2, (top + bottom - height) / 2);
            let _ = MoveWindow(self.window, x, y, width, height, false);
            let _ = ShowWindow(self.window, SW_SHOWDEFAULT);
            let _ = SetForegroundWindow(self.window);
            let _ = SetFocus(Some(if self.rows.borrow().is_empty() { self.item(ADD) } else { self.item(WALLPAPERS) }));
        }
        if !self.app.system.background_running() {
            self.attempt(self.app.system.start_background());
        }
    }

    fn item(&self, id: i32) -> HWND {
        // SAFETY: every id was given to a control.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
    }

    /// The part of the screen that the taskbar leaves free.
    fn work_area(&self) -> RECT {
        ui::monitor_of(self.window).rcWork
    }

    fn scaled(&self, length: i32) -> i32 {
        length * self.dpi.get() as i32 / 96
    }

    /// Fonts and thumbnails of the right size for the screen the window is on.
    fn dress(&self) {
        let fonts = Fonts::new(self.dpi.get());
        fonts.apply(self.window, &HEADINGS);
        drop(self.fonts.replace(fonts));
        for combo in [INTERVAL, MODE, LIMIT] {
            // As high as the buttons next to them.
            send(self.item(combo), CB_SETITEMHEIGHT, usize::MAX, self.scaled(20) as isize);
        }
        let (width, height) = (self.scaled(160), self.scaled(90));
        let list = self.item(WALLPAPERS);
        let images = self.thumbnails.resize(width, height);
        let old = send(list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, images.0);
        // SAFETY: nobody uses the old list any more.
        let _ = unsafe { ImageList_Destroy(Some(HIMAGELIST(old))) };
        let (x, y) = (width + self.scaled(16), height + self.scaled(38));
        send(list, LVM_SETICONSPACING, 0, (y << 16 | x) as isize);
    }

    fn layout(&self) {
        let layout = Layout::new(self.window, self.dpi.get());
        let (width, height) = (layout.width, layout.height);
        let place = |id: i32, x: i32, y: i32, w: i32, h: i32| layout.place(id, x, y, w, h);
        const EDGE: i32 = 12;
        const GAP: i32 = 8;
        const HEADING: i32 = 20;
        const ROW: i32 = 26;
        let row = |ids: &[(i32, i32)], mut x: i32, y: i32| {
            for (id, width) in ids {
                place(*id, x, y, *width, ROW);
                x += width + GAP;
            }
        };

        let status = height - EDGE - ROW;
        let settings = status - 4 - 3 * (ROW + GAP) - HEADING;
        let buttons = settings - GAP - EDGE - ROW;
        let list_top = EDGE + HEADING + 4;
        let list_height = buttons - GAP - list_top;

        let left = 270;
        place(COLLECTIONS_HEADING, EDGE, EDGE, left, HEADING);
        place(COLLECTIONS, EDGE, list_top, left, list_height);
        row(&[(ADD, 84), (REFRESH, 85), (REMOVE, 85)], EDGE, buttons);
        let x = EDGE + left + EDGE;
        place(WALLPAPERS_HEADING, x, EDGE, width - x - EDGE, HEADING);
        place(WALLPAPERS, x, list_top, width - x - EDGE, list_height);
        row(&[(SHOW, 130), (VIEW, 90), (OPEN_FOLDER, 100)], x, buttons);

        place(LINE, EDGE, settings - GAP, width - 2 * EDGE, 1);
        let line = |number: i32| settings + HEADING + 4 + number * (ROW + GAP);
        place(SLIDESHOW_HEADING, EDGE, settings, 200, HEADING);
        row(&[(TOGGLE, 84), (PREVIOUS, 85), (NEXT, 85)], EDGE, line(0));
        row(&[(INTERVAL_LABEL, 84), (INTERVAL, 178)], EDGE, line(1));
        place(NEXT_CHANGE, EDGE, line(2) - 4, left, HEADING);

        place(DISPLAY_HEADING, x, settings, 130, HEADING);
        place(MODE, x, line(0), 130, ROW);

        let x = x + 130 + 3 * GAP;
        place(SETTINGS_HEADING, x, settings, 200, HEADING);
        row(&[(STARTUP, 150), (LIMIT_LABEL, 118), (LIMIT, 100)], x, line(0));
        row(&[(CHANGE_FOLDER, 118), (FOLDER, width - x - EDGE - 118 - GAP)], x, line(1));
        row(&[(REPOSITORY, 118), (REPOSITORY_NAME, width - x - EDGE - 118 - GAP)], x, line(2));

        place(STATUS, EDGE, status, width - 2 * EDGE - 84 - GAP, ROW);
        place(STOP, width - EDGE - 84, status, 84, ROW);
        drop(layout);
        self.fit_columns();
    }

    /// Gives the names of the collections all the space that the numbers don't need.
    fn fit_columns(&self) {
        let list = self.item(COLLECTIONS);
        let width_of = |row: &Row| {
            let text = ui::wide(&row.number());
            send(list, LVM_GETSTRINGWIDTHW, 0, text.as_ptr() as isize)
        };
        let numbers = self.rows.borrow().iter().map(width_of).max().unwrap_or(0) + self.scaled(16) as isize;
        let mut area = RECT::default();
        // SAFETY: plain query.
        let _ = unsafe { GetClientRect(list, &mut area) };
        send(list, LVM_SETCOLUMNWIDTH, 0, area.right as isize - numbers);
        send(list, LVM_SETCOLUMNWIDTH, 1, numbers);
    }

    /// Shows how things stand on disk.
    fn reload(&self) {
        let (settings, state) = match self.app.store.load() {
            Ok(loaded) => loaded,
            // Keep showing what was there, rather than nothing.
            Err(error) => return set_text(self.item(STATUS), &error.to_string()),
        };
        let to_row = |collection: &Collection| Row {
            collection: collection.clone(),
            count: self.app.images(&settings, collection).len(),
        };
        let rows: Vec<_> = settings.collections.iter().map(to_row).collect();
        if rows != *self.rows.borrow() {
            self.fill_collections(rows);
        }
        self.fill_wallpapers();

        let running = settings.slideshow && self.app.system.background_running();
        set_text(self.item(TOGGLE), if running { "&Pause" } else { "Res&ume" });
        let next = match (&state.problem, self.app.due()) {
            (Some(problem), _) => problem.clone(),
            (None, _) if settings.slideshow && !running => "The tray icon is closed".into(),
            (None, Some(due)) => format!("Next change: {}", self.app.system.time_text(due)),
            (None, None) if settings.slideshow => "Waiting for wallpapers".into(),
            (None, None) => "Paused".into(),
        };
        set_text(self.item(NEXT_CHANGE), &next);
        self.fill_combo(INTERVAL, &INTERVALS, settings.interval_minutes, text::interval);
        self.fill_combo(MODE, &[0, 1, 2, 3, 4, 5], settings.mode as u32, |mode| Mode::ALL[mode as usize].name().into());
        let limits: Vec<_> = LIMITS.into_iter().chain([u32::MAX]).collect();
        let limit_name = |limit| if limit == u32::MAX { "No limit".into() } else { text::size(u64::from(limit) << 20) };
        self.fill_combo(LIMIT, &limits, settings.limit_mb.unwrap_or(u32::MAX), limit_name);
        let checked = if self.app.system.starts_with_windows() { BST_CHECKED } else { BST_UNCHECKED };
        send(self.item(STARTUP), BM_SETCHECK, checked.0 as usize, 0);
        set_text(self.item(FOLDER), &self.app.folder(&settings).display().to_string());
        let repository = settings.repository.as_ref().map(Source::name);
        set_text(self.item(REPOSITORY_NAME), &repository.unwrap_or("Not connected".into()));
        if self.pending.get() == 0 {
            let shown = self.app.shown(&settings, &state);
            let names: Vec<_> = shown.iter().map(|shown| self.app.describe(&settings, &shown.image)).collect();
            let text = if names.is_empty() { String::new() } else { format!("Now showing {}", names.join(" and ")) };
            set_text(self.item(STATUS), &text);
        }
    }

    fn fill_collections(&self, rows: Vec<Row>) {
        self.filling.set(true);
        let list = self.item(COLLECTIONS);
        send(list, LVM_DELETEALLITEMS, 0, 0);
        for (index, row) in rows.iter().enumerate() {
            ui::list_add_row(list, &[&row.collection.name(), &row.number()]);
            // The check box is one of the item's "state images": 1 is unchecked, 2 is checked.
            let check = (1 + u32::from(row.collection.enabled)) << 12;
            ui::list_set_state(list, index, check, LVIS_STATEIMAGEMASK.0);
        }
        // Open the collection that was just added. Otherwise stay where we are, or begin with
        // the first one.
        let was_open = self.open.borrow().as_ref().map(|open| open.dir.clone());
        let is_new = |row: &Row| self.rows.borrow().iter().all(|old| old.collection.dir != row.collection.dir);
        let added = rows.iter().position(is_new).filter(|_| was_open.is_some());
        let stay = || rows.iter().position(|row| Some(&row.collection.dir) == was_open.as_ref());
        let selected = added.or_else(stay).unwrap_or(0);
        let open = rows.get(selected).map(|row| row.collection.clone());
        *self.open.borrow_mut() = open;
        *self.rows.borrow_mut() = rows;
        ui::list_set_state(list, selected, SELECTION, SELECTION);
        self.fit_columns();
        self.filling.set(false);
    }

    fn fill_wallpapers(&self) {
        let settings = self.app.settings();
        let open = self.open.borrow().clone();
        let name = |image: wallpaper_manager::sync::LocalImage, collection: &Collection| {
            format!("{}/{}", collection.dir, image.path)
        };
        let images: Vec<_> = open
            .iter()
            .flat_map(|open| self.app.images(&settings, open).into_iter().map(|image| name(image, open)))
            .collect();
        let heading = match &open {
            Some(open) => format!("Wallpapers in {}: {}", open.name(), text::grouped(images.len() as u64)),
            None => "Wallpapers".into(),
        };
        set_text(self.item(WALLPAPERS_HEADING), &heading);
        self.enable(REFRESH, open.as_ref().is_some_and(|open| open.source.is_some()));
        for id in [REMOVE, OPEN_FOLDER] {
            self.enable(id, open.is_some());
        }
        if images != *self.images.borrow() {
            let list = self.item(WALLPAPERS);
            let folder_of =
                |images: &[String]| images.first().and_then(|image| image.split('/').next()).map(String::from);
            let same_collection = folder_of(&images) == folder_of(&self.images.borrow());
            let count = images.len();
            // The selection of the list is a position, but what matters is the image.
            let selected = self.selected_image();
            let position = selected.and_then(|selected| images.iter().position(|image| *image == selected));
            *self.images.borrow_mut() = images;
            let scroll = if same_collection { LVSICF_NOSCROLL as isize } else { 0 };
            send(list, LVM_SETITEMCOUNT, count, scroll);
            // Windows is done now. Wine has to be told to arrange the items and to look again.
            send(list, LVM_ARRANGE, LVA_DEFAULT as usize, 0);
            send(list, LVM_SETITEMCOUNT, count, scroll);
            if ui::list_selected(list) != position {
                ui::list_set_state(list, usize::MAX, 0, SELECTION);
                if let Some(position) = position {
                    ui::list_set_state(list, position, SELECTION, SELECTION);
                }
            }
        }
        self.enable_wallpaper_buttons();
    }

    fn enable_wallpaper_buttons(&self) {
        self.enable(SHOW, self.selected_image().is_some());
        self.enable(VIEW, !self.images.borrow().is_empty());
    }

    fn enable(&self, id: i32, on: bool) {
        // SAFETY: one of our controls.
        let _ = unsafe { EnableWindow(self.item(id), on) };
    }

    /// Fills a drop-down list with choices and selects the current one.
    fn fill_combo(&self, id: i32, choices: &[u32], current: u32, name: impl Fn(u32) -> String) {
        let combo = self.item(id);
        if self.chosen(id) == Some(current) || send(combo, CB_GETDROPPEDSTATE, 0, 0) != 0 {
            return;
        }
        let mut choices = choices.to_vec();
        if !choices.contains(&current) {
            choices.push(current);
            choices.sort();
        }
        send(combo, CB_RESETCONTENT, 0, 0);
        for (index, choice) in choices.iter().enumerate() {
            send(combo, CB_ADDSTRING, 0, ui::wide(&name(*choice)).as_ptr() as isize);
            send(combo, CB_SETITEMDATA, index, *choice as isize);
        }
        send(combo, CB_SETCURSEL, choices.iter().position(|choice| *choice == current).unwrap_or(0), 0);
    }

    fn chosen(&self, combo: i32) -> Option<u32> {
        let combo = self.item(combo);
        let index = usize::try_from(send(combo, CB_GETCURSEL, 0, 0)).ok()?;
        Some(send(combo, CB_GETITEMDATA, index, 0) as u32)
    }

    fn selected_image(&self) -> Option<String> {
        let index = ui::list_selected(self.item(WALLPAPERS))?;
        self.images.borrow().get(index).cloned()
    }

    fn command(&self, id: i32, code: u32) {
        let app = self.app;
        let open = self.open.borrow().clone();
        match (id, code) {
            (ADD, BN_CLICKED) => {
                let last_link = self.last_link.borrow().clone();
                let begin = |choice, contents| self.begin(Job::Pick(choice, contents, self.browser.number()));
                let stop = || self.stop();
                if let Some(wish) = browse::browse(self.window, app, &last_link, &self.browser, &begin, &stop) {
                    *self.last_link.borrow_mut() = wish.0.clone();
                    self.begin(Job::Add(wish));
                }
            }
            (REFRESH, BN_CLICKED) => {
                if let Some(open) = open {
                    self.begin(Job::Refresh(open));
                }
            }
            (REMOVE, BN_CLICKED) => {
                let Some(open) = open else { return };
                let count = text::count(self.images.borrow().len(), "downloaded wallpaper");
                if ui::confirm(self.window, &format!("Remove {} and delete its {count}?", open.name())) {
                    self.attempt(app.remove(&open));
                }
            }
            // The Enter key counts as the OK button of a dialog.
            (SHOW | 1, BN_CLICKED) => {
                // SAFETY: plain query.
                let on_list = unsafe { GetFocus() } == self.item(WALLPAPERS);
                if let Some(image) = self.selected_image().filter(|_| id == SHOW || on_list) {
                    let RECT { left, top, .. } = ui::monitor_of(self.window).rcMonitor;
                    self.attempt(app.show(&image, None, (left, top)));
                }
            }
            (VIEW, BN_CLICKED) => self.view(),
            (OPEN_FOLDER, BN_CLICKED) => {
                if let Some(open) = open {
                    ui::open(&app.folder(&app.settings()).join(open.dir).display().to_string());
                }
            }
            (TOGGLE, BN_CLICKED) => {
                let running = app.settings().slideshow && app.system.background_running();
                self.attempt(if running { app.stop() } else { app.start() });
            }
            (PREVIOUS, BN_CLICKED) => self.attempt(app.previous()),
            (NEXT, BN_CLICKED) => self.attempt(app.next()),
            (INTERVAL, CBN_SELCHANGE) => {
                if let Some(minutes) = self.chosen(INTERVAL) {
                    self.attempt(app.set_interval(minutes));
                }
            }
            (MODE, CBN_SELCHANGE) => {
                if let Some(mode) = self.chosen(MODE) {
                    self.attempt(app.set_mode(Mode::ALL[mode as usize]));
                }
            }
            (LIMIT, CBN_SELCHANGE) => {
                if let Some(limit) = self.chosen(LIMIT) {
                    self.attempt(app.set_limit((limit != u32::MAX).then_some(limit)));
                }
            }
            (STARTUP, BN_CLICKED) => {
                let on = send(self.item(STARTUP), BM_GETCHECK, 0, 0) == BST_CHECKED.0 as isize;
                self.attempt(app.system.set_starts_with_windows(on));
            }
            (CHANGE_FOLDER, BN_CLICKED) => {
                if let Some(folder) = ui::pick_folder(self.window, w!("Where should wallpapers be kept?")) {
                    self.begin(Job::Move(folder));
                }
            }
            (REPOSITORY, BN_CLICKED) => {
                connect::ask(self.window, app, false);
                self.reload();
            }
            (STOP, BN_CLICKED) => self.stop(),
            _ => {}
        }
    }

    /// Shows the selected wallpaper across the whole screen, and from there the others.
    fn view(&self) {
        let list = self.item(WALLPAPERS);
        let images = self.images.borrow().clone();
        if images.is_empty() {
            return;
        }
        let start = ui::list_selected(list).unwrap_or_else(|| ui::list_visible(list, images.len()).start);
        let settings = self.app.settings();
        let files: Vec<_> = images.iter().map(|image| self.app.file(&settings, image)).collect();
        let to_item = |(image, file): (&String, &PathBuf)| Item {
            name: image.split_once('/').map_or(image.as_str(), |(_, path)| path).into(),
            bytes: fs::metadata(file).map_or(0, |metadata| metadata.len()),
        };
        let items = images.iter().zip(&files).map(to_item).collect();
        let load = Arc::new(move |index: usize, _: &dyn Fn() -> bool| {
            fs::read(&files[index]).map(Arc::new).map_err(|error| Error::new(error.to_string()))
        });
        let viewer = Viewer { main: self, images };
        let last = gallery::show(self.window, items, start, load, &viewer);
        // Others may have been downloaded meanwhile, so it may be in another place.
        let last = self.images.borrow().iter().position(|image| *image == viewer.images[last]);
        if let Some(last) = last {
            ui::list_set_state(list, last, SELECTION, SELECTION);
            send(list, LVM_ENSUREVISIBLE, last, 0);
        }
        // SAFETY: one of our controls.
        let _ = unsafe { SetFocus(Some(list)) };
    }

    fn attempt(&self, result: wallpaper_manager::Result<()>) {
        if let Err(error) = result {
            ui::show_error(Some(self.window), &error.to_string());
            self.reload();
        }
    }

    fn notify(&self, lparam: LPARAM) -> LRESULT {
        // SAFETY: this and the casts below follow the documentation of each notification.
        let header = unsafe { &*(lparam.0 as *const NMHDR) };
        match (header.idFrom as i32, header.code) {
            (COLLECTIONS, LVN_ITEMCHANGED) if !self.filling.get() => {
                let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                self.collection_changed(change);
            }
            (COLLECTIONS | WALLPAPERS, LVN_KEYDOWN) => {
                let key = unsafe { &*(lparam.0 as *const NMLVKEYDOWN) }.wVKey;
                if key == VK_F5.0 {
                    self.command(REFRESH, BN_CLICKED);
                } else if key == VK_DELETE.0 && header.idFrom as i32 == COLLECTIONS {
                    self.command(REMOVE, BN_CLICKED);
                }
            }
            (COLLECTIONS, LVN_GETEMPTYMARKUP) => {
                return unsafe { ui::list_empty_text(lparam, "Click Add to get wallpapers from GitHub.") };
            }
            (WALLPAPERS, LVN_GETEMPTYMARKUP) => {
                return unsafe { ui::list_empty_text(lparam, "Nothing has been downloaded yet.") };
            }
            (WALLPAPERS, LVN_GETDISPINFOW) => {
                self.describe_item(unsafe { &mut (*(lparam.0 as *mut NMLVDISPINFOW)).item })
            }
            (WALLPAPERS, LVN_GETINFOTIPW) => {
                let tip = unsafe { &*(lparam.0 as *const NMLVGETINFOTIPW) };
                if let Some(image) = self.images.borrow().get(tip.iItem as usize) {
                    let path = image.split_once('/').map_or(image.as_str(), |(_, path)| path);
                    unsafe { ui::copy_text(path, tip.pszText, tip.cchTextMax) };
                }
            }
            (WALLPAPERS, LVN_ODFINDITEMW) => {
                let search = unsafe { &*(lparam.0 as *const NMLVFINDITEMW) };
                return LRESULT(self.find_item(search));
            }
            (WALLPAPERS, LVN_ITEMCHANGED | LVN_ODSTATECHANGED) => self.enable_wallpaper_buttons(),
            (WALLPAPERS, LVN_ITEMACTIVATE) => self.command(SHOW, BN_CLICKED),
            _ => {}
        }
        LRESULT(0)
    }

    fn collection_changed(&self, change: &NMLISTVIEW) {
        let changed = change.uNewState ^ change.uOldState;
        let row = self.rows.borrow().get(change.iItem as usize).map(|row| row.collection.clone());
        let Some(collection) = row else { return };
        if changed & LVIS_STATEIMAGEMASK.0 != 0 {
            let on = change.uNewState & LVIS_STATEIMAGEMASK.0 == 2 << 12;
            self.rows.borrow_mut()[change.iItem as usize].collection.enabled = on;
            self.attempt(self.app.set_enabled(&collection, on));
        }
        if changed & change.uNewState & LVIS_SELECTED.0 != 0 {
            *self.open.borrow_mut() = Some(collection);
            self.fill_wallpapers();
        }
    }

    /// Tells the list what to show for one wallpaper.
    fn describe_item(&self, item: &mut LVITEMW) {
        let images = self.images.borrow();
        let Some(image) = images.get(item.iItem as usize) else { return };
        if item.mask.contains(LVIF_TEXT) {
            // SAFETY: the list provides a buffer of this size.
            unsafe { ui::copy_text(image.rsplit('/').next().unwrap_or_default(), item.pszText, item.cchTextMax) };
        }
        if item.mask.contains(LVIF_IMAGE) {
            let place = self.thumbnails.place(image);
            item.iImage = place.unwrap_or(0);
            if place.is_none() && !self.thumbnails_wanted.replace(true) {
                // Once the list has been painted, load everything that is missing in one go.
                // SAFETY: a message without pointers to our own window.
                let _ = unsafe { PostMessageW(Some(self.window), LOAD_THUMBNAILS, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    /// Finds the next wallpaper whose name begins with what the user types, or returns -1.
    fn find_item(&self, search: &NMLVFINDITEMW) -> isize {
        if search.lvfi.flags.0 & (LVFI_STRING.0 | LVFI_PARTIAL.0) == 0 || search.lvfi.psz.is_null() {
            return -1;
        }
        // SAFETY: with these flags, it is a zero-terminated string.
        let typed = String::from_utf16_lossy(unsafe { search.lvfi.psz.as_wide() }).to_lowercase();
        let images = self.images.borrow();
        let start = usize::try_from(search.iStart).unwrap_or(0);
        let mut indexes = (start..images.len()).chain(0..start.min(images.len()));
        let begins =
            |index: &usize| images[*index].rsplit('/').next().unwrap_or_default().to_lowercase().starts_with(&typed);
        indexes.find(begins).map_or(-1, |index| index as isize)
    }

    fn load_thumbnails(&self) {
        self.thumbnails_wanted.set(false);
        let images = self.images.borrow().clone();
        let visible = ui::list_visible(self.item(WALLPAPERS), images.len());
        let settings = self.app.settings();
        let reader = |image: &String| -> Reader {
            let file = self.app.file(&settings, image);
            // Windows itself would keep the file open meanwhile, and then nobody could delete it.
            Box::new(move || fs::read(file).map(Arc::new).map_err(|error| Error::new(error.to_string())))
        };
        self.thumbnails.show(images[visible].iter().map(|image| (image.clone(), reader(image))).collect());
    }

    fn begin(&self, job: Job) {
        if let Some(jobs) = &*self.jobs.borrow() {
            self.pending.set(self.pending.get() + 1);
            let _ = jobs.send((job, self.stop.borrow().clone()));
        }
        self.set_busy();
    }

    /// Ends all jobs that there are, but not those that are begun after that.
    fn stop(&self) {
        self.stop.take().store(true, Ordering::Relaxed);
        // A file that is on its way to GitHub still gets there.
        self.say("Stopping...");
    }

    /// Says what is going on, here and in the window for browsing.
    fn say(&self, text: &str) {
        set_text(self.item(STATUS), text);
        self.browser.say(text);
    }

    fn set_busy(&self) {
        let is_busy = self.pending.get() > 0;
        // SAFETY: one of our controls.
        let _ = unsafe { ShowWindow(self.item(STOP), if is_busy { SW_SHOWNA } else { SW_HIDE }) };
        self.browser.set_busy(is_busy);
    }

    fn take_updates(&self) {
        let mut problem = None;
        let mut progress = None;
        while let Ok(update) = self.updates.try_recv() {
            match update {
                Update::Thumbnail(thumbnail) => {
                    let name = thumbnail.name.clone();
                    if self.thumbnails.store(thumbnail) {
                        let index = self.images.borrow().iter().position(|image| *image == name);
                        if let Some(index) = index {
                            send(self.item(WALLPAPERS), LVM_REDRAWITEMS, index, index as isize);
                        }
                    }
                }
                Update::Progress(text) => progress = Some(text),
                Update::Done { result, important, news, added, picked } => {
                    // There is no need to offer it again.
                    if added.is_some_and(|link| link == *self.last_link.borrow()) {
                        self.last_link.borrow_mut().clear();
                    }
                    self.pending.set(self.pending.get() - 1);
                    self.set_busy();
                    self.reload();
                    if let Some((window, missing)) = picked {
                        self.browser.picked(window, missing);
                    }
                    if news {
                        self.thumbnails.forget();
                        let last = self.images.borrow().len() as isize;
                        send(self.item(WALLPAPERS), LVM_REDRAWITEMS, 0, last);
                    }
                    let text = match result {
                        Ok(text) => text,
                        Err(error) => {
                            let text = error.to_string();
                            if important && error != Error::Cancelled {
                                problem = Some(text.clone());
                            }
                            text
                        }
                    };
                    progress = Some(text);
                }
            }
        }
        if let Some(mut text) = progress {
            if self.pending.get() > 1 {
                text = format!("{}. {} more waiting", text.trim_end_matches('.'), self.pending.get() - 1);
            }
            // Let new wallpapers appear while they are downloaded, but not too often.
            if self.last_look.get().is_none_or(|time| time.elapsed() > Duration::from_secs(1)) {
                self.reload();
                self.last_look.set(Some(Instant::now()));
            }
            self.say(&text);
        }
        if let Some(problem) = problem {
            ui::show_error(Some(ui::front(self.window)), &problem);
        }
    }
}

/// What can be done with the wallpapers of a collection in the gallery.
struct Viewer<'a> {
    main: &'a Main,
    images: Vec<String>,
}

impl gallery::Use for Viewer<'_> {
    fn button(&self, _: usize) -> &'static str {
        "&Set as wallpaper"
    }

    fn note(&self, index: usize) -> &'static str {
        let app = self.main.app;
        let is_shown = app.shown(&app.settings(), &app.state()).iter().any(|shown| shown.image == self.images[index]);
        if is_shown { "on the desktop" } else { "" }
    }

    fn act(&self, index: usize, window: HWND) {
        let RECT { left, top, .. } = ui::monitor_of(window).rcMonitor;
        if let Err(error) = self.main.app.show(&self.images[index], None, (left, top)) {
            ui::show_error(Some(window), &error.to_string());
        }
    }
}
