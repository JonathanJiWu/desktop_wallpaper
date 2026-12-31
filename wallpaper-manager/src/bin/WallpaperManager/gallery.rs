//! One wallpaper across the whole screen, and from there the next one or the one before.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use wallpaper_manager::win::Com;
use wallpaper_manager::{Error, Result, text};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::decode::{Decoder, Picture, Size};
use crate::ui::{self, Fonts, Handler, Layout, set_text};

pub struct Item {
    pub name: String,
    pub bytes: u64,
}

/// Gets the content of the file with this number, on another thread, unless the function says that
/// nobody is interested any more.
pub type Load = Arc<dyn Fn(usize, &dyn Fn() -> bool) -> Result<Arc<Vec<u8>>> + Send + Sync>;

/// What the user can do with the pictures.
pub trait Use {
    /// The text of the button for that.
    fn button(&self, index: usize) -> &'static str;
    /// What there is to say about a picture. Empty for nothing.
    fn note(&self, index: usize) -> &'static str;
    /// `window` is that of the gallery.
    fn act(&self, index: usize, window: HWND);
}

/// Another thread has decoded a picture.
const NEWS: u32 = WM_APP + 2;

/// The timer that hides the controls when nothing has happened for this many milliseconds.
const REST: usize = 1;
const REST_AFTER: u32 = 3000;

const PREVIOUS: i32 = 300;
const NEXT: i32 = 301;
const CAPTION: i32 = 302;
const ACT: i32 = 303;
const ZOOM: i32 = 304;
const CLOSE: i32 = IDCANCEL.0;
const CONTROLS: [i32; 6] = [PREVIOUS, NEXT, CAPTION, ACT, ZOOM, CLOSE];

/// The height of the bar with the controls, in units of 1/96 inch.
const BAR: i32 = 46;

/// However fast someone leafs through the pictures, no more than this many are loaded at a time.
const AT_ONCE: usize = 3;

/// Pictures that need more memory than this aren't shown pixel by pixel, only enlarged. That is as
/// much as two screens with 8K.
const LARGEST: usize = 1 << 28;

struct Gallery<'a> {
    window: HWND,
    dpi: u32,
    /// The size of the screen.
    area: Size,
    _fonts: Fonts,
    items: Vec<Item>,
    load: Load,
    user: &'a dyn Use,
    at: Cell<usize>,
    /// The same for the other threads.
    center: Arc<AtomicUsize>,
    /// This picture and its neighbours, as large as the screen allows, or why they can't be shown.
    pictures: RefCell<HashMap<usize, Result<Canvas>>>,
    under_way: RefCell<HashSet<usize>>,
    zoom: Cell<Option<Zoom>>,
    /// The picture in its real size, once someone wanted to see it.
    real: RefCell<Option<Canvas>>,
    tell: Sender<News>,
    news: Receiver<News>,
    has_bar: Cell<bool>,
    mouse: Cell<POINT>,
    /// Where the left button was pressed, and what was visible then.
    grip: Cell<Option<(POINT, POINT)>>,
    /// How far the wheel has been turned since the last step. Touchpads turn it a little at a time.
    wheel: Cell<i32>,
    done: Cell<bool>,
}

/// The part of a picture in its real size that is in the middle of the screen, in pixels.
#[derive(Clone, Copy)]
struct Zoom {
    x: i32,
    y: i32,
}

struct News {
    index: usize,
    /// Whether it is the picture in its real size.
    is_real: bool,
    picture: Result<Picture>,
}

/// A picture that Windows can draw.
struct Canvas {
    context: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    size: Size,
    full: Size,
}

impl Canvas {
    fn new(picture: &Picture) -> Option<Self> {
        let (size, full) = (picture.size, picture.full);
        let header = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0,
            biHeight: -size.1, // From top to bottom.
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
        let mut bits = ptr::null_mut();
        // SAFETY: the bitmap has room for exactly these pixels. Everything is given back in `drop`.
        unsafe {
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            ptr::copy_nonoverlapping(picture.pixels.as_ptr(), bits.cast(), picture.pixels.len());
            let context = CreateCompatibleDC(None);
            let old = SelectObject(context, bitmap.into());
            Some(Canvas { context, bitmap, old, size, full })
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: all of it is ours.
        unsafe {
            SelectObject(self.context, self.old);
            let _ = DeleteDC(self.context);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

/// Covers the owner's monitor until the user has seen enough. Returns the picture that was shown
/// last.
pub fn show(owner: HWND, items: Vec<Item>, start: usize, load: Load, user: &dyn Use) -> usize {
    let style = WS_POPUP | WS_CLIPCHILDREN;
    let class = w!("WallpaperManagerGallery");
    let Ok(window) = ui::create_window::<Gallery>(class, ui::TITLE, style, Some(owner)) else { return start };
    let RECT { left, top, right, bottom } = ui::monitor_of(owner).rcMonitor;
    let area = (right - left, bottom - top);
    // SAFETY: plain calls with our own window.
    let dpi = unsafe {
        let _ = MoveWindow(window, left, top, area.0, area.1, false);
        GetDpiForWindow(window)
    };
    create_controls(window);
    let fonts = Fonts::new(dpi);
    fonts.apply(window, &[]);
    let (tell, news) = channel();
    let gallery = Gallery {
        window,
        dpi,
        area,
        _fonts: fonts,
        items,
        load,
        user,
        at: Cell::new(start),
        center: Arc::new(AtomicUsize::new(start)),
        pictures: RefCell::default(),
        under_way: RefCell::default(),
        zoom: Cell::new(None),
        real: RefCell::default(),
        tell,
        news,
        has_bar: Cell::new(true),
        mouse: Cell::default(),
        grip: Cell::new(None),
        wheel: Cell::new(0),
        done: Cell::new(false),
    };
    ui::set_handler(window, &gallery);
    gallery.layout();
    gallery.go(start);
    gallery.stay_awake();
    // SAFETY: plain query.
    let _ = unsafe { GetCursorPos(gallery.mouse.as_ptr()) };
    ui::run_dialog(window, owner, window, &gallery.done, |message| gallery.take_key(message));
    // Nobody needs what is still being loaded.
    gallery.center.store(usize::MAX, Ordering::Relaxed);
    gallery.at.get()
}

fn create_controls(window: HWND) {
    const BUTTON: PCWSTR = w!("Button");
    let (tab, none) = (WS_TABSTOP.0, PCWSTR::null());
    let caption = SS_CENTERIMAGE.0 | SS_ENDELLIPSIS.0 | SS_NOPREFIX.0;
    for (id, class, text, style) in [
        (PREVIOUS, BUTTON, w!("&Previous"), tab),
        (NEXT, BUTTON, w!("&Next"), tab),
        (CAPTION, w!("Static"), none, caption),
        (ACT, BUTTON, none, tab),
        (ZOOM, BUTTON, w!("&Actual size"), tab),
        (CLOSE, BUTTON, w!("Close"), tab),
    ] {
        ui::add_control(window, id, class, text, style);
    }
}

impl Handler for Gallery<'_> {
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let point = || POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: (lparam.0 >> 16 & 0xFFFF) as i16 as i32 };
        match message {
            WM_PAINT => self.paint(),
            WM_ERASEBKGND => return Some(LRESULT(1)),
            NEWS => self.take_news(),
            WM_COMMAND => {
                self.command((wparam.0 & 0xFFFF) as i32);
                // The keys are for the pictures again.
                // SAFETY: our own window.
                let _ = unsafe { SetFocus(Some(self.window)) };
            }
            WM_MOUSEMOVE => self.move_mouse(point()),
            // Buttons that can't be used at the moment and the caption leave the click to the window.
            WM_LBUTTONDOWN if self.has_bar.get() && point().y >= self.bar().top => {}
            WM_LBUTTONDOWN => {
                let Zoom { x, y } = self.zoom.get().unwrap_or(Zoom { x: 0, y: 0 });
                self.grip.set(Some((point(), POINT { x, y })));
                // SAFETY: our own window.
                unsafe { SetCapture(self.window) };
            }
            WM_LBUTTONUP => {
                // SAFETY: plain call.
                let _ = unsafe { ReleaseCapture() };
                if let Some((start, _)) = self.grip.take()
                    && !is_far(start, point())
                {
                    self.toggle_zoom(Some(point()));
                }
            }
            WM_MOUSEWHEEL => {
                let turned = self.wheel.get() + i32::from((wparam.0 >> 16) as i16);
                self.wheel.set(turned % WHEEL_DELTA as i32);
                self.step(-(turned / WHEEL_DELTA as i32) as isize);
            }
            WM_TIMER => self.rest(),
            // While there is a message in front, the mouse doesn't bring back its pointer.
            WM_ENABLE => self.stay_awake(),
            // Without a pointer, only the picture is left.
            WM_SETCURSOR if !self.has_bar.get() => {
                // SAFETY: plain call.
                unsafe { SetCursor(None) };
                return Some(LRESULT(1));
            }
            // It wouldn't cover the screen any more.
            WM_CLOSE | WM_DISPLAYCHANGE => self.done.set(true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

impl Gallery<'_> {
    fn item(&self, id: i32) -> HWND {
        // SAFETY: every id was given to a control.
        unsafe { GetDlgItem(Some(self.window), id) }.unwrap_or_default()
    }

    fn scaled(&self, length: i32) -> i32 {
        length * self.dpi as i32 / 96
    }

    fn layout(&self) {
        let layout = Layout::new(self.window, self.dpi);
        let (width, y) = (layout.width, layout.height - BAR + 10);
        layout.place(PREVIOUS, 12, y, 84, 26);
        layout.place(NEXT, 104, y, 84, 26);
        layout.place(CAPTION, 204, y, width - 204 - 350, 26);
        layout.place(ACT, width - 338, y, 130, 26);
        layout.place(ZOOM, width - 200, y, 100, 26);
        layout.place(CLOSE, width - 92, y, 80, 26);
    }

    /// Handles the keys that are for the pictures, not for the controls.
    fn take_key(&self, message: &MSG) -> bool {
        // The controls can't be reached while they are hidden.
        if [WM_KEYDOWN, WM_SYSKEYDOWN].contains(&message.message) {
            self.stay_awake();
        }
        if message.message != WM_KEYDOWN || message.hwnd != self.window {
            return false;
        }
        // Held down since before the picture was there, for example.
        let is_repeated = message.lParam.0 >> 30 & 1 == 1;
        let part = |length: i32| length / 8;
        match (VIRTUAL_KEY(message.wParam.0 as u16), self.zoom.get()) {
            (VK_ESCAPE | VK_F11, _) => self.done.set(true),
            (VK_LEFT, Some(_)) => self.pan(-part(self.area.0), 0),
            (VK_RIGHT, Some(_)) => self.pan(part(self.area.0), 0),
            (VK_UP, Some(_)) => self.pan(0, -part(self.area.1)),
            (VK_DOWN, Some(_)) => self.pan(0, part(self.area.1)),
            (VK_LEFT | VK_UP | VK_PRIOR | VK_BACK, _) => self.step(-1),
            (VK_RIGHT | VK_DOWN | VK_NEXT, _) => self.step(1),
            (VK_HOME, _) => self.go(0),
            (VK_END, _) => self.go(self.items.len() - 1),
            (VK_SPACE | VK_RETURN, _) if !is_repeated => self.command(ACT),
            (VK_Z, _) => self.toggle_zoom(None),
            _ => return false,
        }
        true
    }

    fn command(&self, id: i32) {
        match id {
            PREVIOUS => self.step(-1),
            NEXT => self.step(1),
            ACT => {
                self.user.act(self.at.get(), self.window);
                self.describe();
            }
            ZOOM => self.toggle_zoom(None),
            CLOSE => self.done.set(true),
            _ => {}
        }
        self.stay_awake();
    }

    fn step(&self, by: isize) {
        let next = self.at.get().saturating_add_signed(by).min(self.items.len() - 1);
        if next != self.at.get() {
            self.go(next);
        }
    }

    fn go(&self, index: usize) {
        self.at.set(index);
        self.center.store(index, Ordering::Relaxed);
        self.zoom.set(None);
        *self.real.borrow_mut() = None;
        self.pictures.borrow_mut().retain(|other, _| other.abs_diff(index) <= 1);
        self.prepare();
        self.describe();
        self.redraw();
    }

    /// Gets the picture that is shown, and once it is there, the ones beside it, which are probably
    /// next. One after the other, because the first is what someone is waiting for.
    fn prepare(&self) {
        let index = self.at.get();
        let order = [index, index + 1, index.wrapping_sub(1)].into_iter().filter(|index| *index < self.items.len());
        let missing = order.into_iter().find(|index| !self.pictures.borrow().contains_key(index));
        // Otherwise it is looked at again when one of them is done.
        let is_possible = self.under_way.borrow().len() < AT_ONCE;
        if let Some(missing) = missing.filter(|_| is_possible)
            && self.under_way.borrow_mut().insert(missing)
        {
            self.decode(missing, false);
        }
    }

    /// Loads and decodes a picture on another thread, for as long as it may be wanted.
    fn decode(&self, index: usize, is_real: bool) {
        let (load, center, tell, area) = (self.load.clone(), self.center.clone(), self.tell.clone(), self.area);
        let window = self.window.0 as isize;
        thread::spawn(move || {
            // Once nobody is interested any more, it stays that way, even if someone comes back.
            let is_wanted = Cell::new(true);
            let still = || {
                is_wanted.set(is_wanted.get() && center.load(Ordering::Relaxed).abs_diff(index) <= 1);
                is_wanted.get()
            };
            let go_on = || if still() { Ok(()) } else { Err(Error::Cancelled) };
            let picture = go_on().and_then(|()| load(index, &still)).and_then(|content| {
                go_on()?;
                let _com = Com::new();
                let problem = |error: windows::core::Error| Error::new(error.message());
                let scale = |full: Size| {
                    let whole = (f64::from(area.0) / f64::from(full.0)).min(f64::from(area.1) / f64::from(full.1));
                    let is_too_large = full.0 as usize * full.1 as usize * 4 > LARGEST;
                    if is_real && !is_too_large { 1.0 } else { whole }
                };
                Decoder::new().and_then(|decoder| decoder.decode(&content, scale)).map_err(problem)
            });
            let picture = match picture {
                // It is still wanted, so trying again at once could go on forever.
                Err(Error::Cancelled) if is_wanted.get() => Err(Error::new("This picture couldn't be loaded.")),
                picture => picture,
            };
            let _ = tell.send(News { index, is_real, picture });
            // SAFETY: a message without pointers. The window may be gone, which is fine.
            let _ = unsafe { PostMessageW(Some(HWND(window as *mut _)), NEWS, WPARAM(0), LPARAM(0)) };
        });
    }

    fn take_news(&self) {
        while let Ok(News { index, is_real, picture }) = self.news.try_recv() {
            let is_current = index == self.at.get();
            let no_memory = || Error::new("There isn't enough memory for this picture.");
            let canvas = picture.and_then(|picture| Canvas::new(&picture).ok_or_else(no_memory));
            if is_real {
                if is_current && self.zoom.get().is_some() {
                    // If it can't be shown or is too large, the smaller one stays.
                    *self.real.borrow_mut() = canvas.ok().filter(|canvas| canvas.size == canvas.full);
                }
            } else {
                self.under_way.borrow_mut().remove(&index);
                // One that isn't wanted any more doesn't count, but it may be wanted again by now.
                if !matches!(canvas, Err(Error::Cancelled)) && index.abs_diff(self.at.get()) <= 1 {
                    self.pictures.borrow_mut().insert(index, canvas);
                }
                self.prepare();
            }
            if is_current {
                self.describe();
                self.redraw();
            }
        }
    }

    /// Shows the picture pixel by pixel, or as a whole again. What is at `point` stays there.
    fn toggle_zoom(&self, point: Option<POINT>) {
        let index = self.at.get();
        let zoom = match (self.zoom.get(), self.pictures.borrow().get(&index)) {
            (None, Some(Ok(canvas))) => {
                let middle = POINT { x: self.area.0 / 2, y: self.area.1 / 2 };
                let point = point.unwrap_or(middle);
                let place = |point: i32, area: i32, size: i32, full: i32| {
                    let in_picture = f64::from(point - (area - size) / 2) * f64::from(full) / f64::from(size);
                    in_picture as i32 - (point - area / 2)
                };
                let x = place(point.x, self.area.0, canvas.size.0, canvas.full.0);
                Some(Zoom { x, y: place(point.y, self.area.1, canvas.size.1, canvas.full.1) })
            }
            _ => None,
        };
        self.zoom.set(zoom);
        *self.real.borrow_mut() = None;
        if zoom.is_some() {
            self.pan(0, 0);
            self.decode(index, true);
        }
        self.describe();
        self.redraw();
    }

    /// Moves the visible part, but not beyond the borders of the picture.
    fn pan(&self, x: i32, y: i32) {
        let pictures = self.pictures.borrow();
        let (Some(zoom), Some(Ok(canvas))) = (self.zoom.get(), pictures.get(&self.at.get())) else { return };
        let limit = |place: i32, area: i32, full: i32| {
            if full <= area { full / 2 } else { place.clamp(area / 2, full - area / 2) }
        };
        let x = limit(zoom.x + x, self.area.0, canvas.full.0);
        self.zoom.set(Some(Zoom { x, y: limit(zoom.y + y, self.area.1, canvas.full.1) }));
        self.redraw();
    }

    fn move_mouse(&self, point: POINT) {
        if let Some((start, before)) = self.grip.get()
            && is_far(start, point)
            && let Some(zoom) = self.zoom.get()
        {
            let (x, y) = (before.x + start.x - point.x, before.y + start.y - point.y);
            self.pan(x - zoom.x, y - zoom.y);
        }
        let mut now = POINT::default();
        // SAFETY: plain query. Windows also sends this message when only a window has moved.
        let _ = unsafe { GetCursorPos(&mut now) };
        if self.mouse.replace(now) != now {
            self.stay_awake();
        }
    }

    /// Shows the controls, and hides them again when nothing has happened for a while.
    fn stay_awake(&self) {
        // SAFETY: a timer of our own window.
        unsafe { SetTimer(Some(self.window), REST, REST_AFTER, None) };
        self.show_bar(true);
    }

    fn rest(&self) {
        // SAFETY: plain queries.
        let is_used = unsafe { GetFocus() != self.window || self.mouse.get().y >= self.bar_top() };
        if !is_used && self.grip.get().is_none() {
            self.show_bar(false);
        }
    }

    fn bar(&self) -> RECT {
        RECT { left: 0, top: self.area.1 - self.scaled(BAR), right: self.area.0, bottom: self.area.1 }
    }

    /// The same as a place on the screen.
    fn bar_top(&self) -> i32 {
        ui::monitor_of(self.window).rcMonitor.top + self.bar().top
    }

    fn show_bar(&self, on: bool) {
        if self.has_bar.replace(on) == on {
            return;
        }
        for id in CONTROLS {
            // SAFETY: one of our controls.
            let _ = unsafe { ShowWindow(self.item(id), if on { SW_SHOWNA } else { SW_HIDE }) };
        }
        // SAFETY: our own window. The pointer comes back with the next move of the mouse.
        unsafe {
            let _ = InvalidateRect(Some(self.window), Some(&self.bar()), false);
            SetCursor(if on { LoadCursorW(None, IDC_ARROW).ok() } else { None });
        }
    }

    /// Says what is shown and what can be done with it.
    fn describe(&self) {
        let index = self.at.get();
        let Item { name, bytes } = &self.items[index];
        let mut parts = vec![name.clone()];
        match self.pictures.borrow().get(&index) {
            Some(Ok(canvas)) => parts.push(format!("{} x {}", canvas.full.0, canvas.full.1)),
            Some(Err(_)) => {}
            None => parts.push("loading".into()),
        }
        parts.push(text::size(*bytes));
        let (number, count) = (text::grouped(index as u64 + 1), text::grouped(self.items.len() as u64));
        parts.push(format!("{number} of {count}"));
        parts.extend(Some(self.user.note(index)).filter(|note| !note.is_empty()).map(String::from));
        set_text(self.item(CAPTION), &parts.join("  |  "));
        set_text(self.item(ACT), self.user.button(index));
        set_text(self.item(ZOOM), if self.zoom.get().is_some() { "Whole pict&ure" } else { "&Actual size" });
        let enable = |id: i32, on: bool| {
            // SAFETY: one of our controls.
            let _ = unsafe { EnableWindow(self.item(id), on) };
        };
        enable(PREVIOUS, index > 0);
        enable(NEXT, index + 1 < self.items.len());
        let is_there = matches!(self.pictures.borrow().get(&index), Some(Ok(_)));
        enable(ZOOM, is_there);
    }

    fn redraw(&self) {
        // SAFETY: our own window.
        let _ = unsafe { InvalidateRect(Some(self.window), None, false) };
    }

    fn paint(&self) {
        let mut paint = PAINTSTRUCT::default();
        // SAFETY: plain drawing between the two calls that belong together.
        unsafe {
            let canvas = BeginPaint(self.window, &mut paint);
            if self.has_bar.get() {
                let bar = self.bar();
                FillRect(canvas, &bar, GetSysColorBrush(COLOR_3DFACE));
                ExcludeClipRect(canvas, bar.left, bar.top, bar.right, bar.bottom);
            }
            self.draw_picture(canvas);
            let _ = EndPaint(self.window, &paint);
        }
    }

    /// Draws the picture and makes everything around it black.
    ///
    /// # Safety
    /// `target` must be a canvas on which can be drawn.
    unsafe fn draw_picture(&self, target: HDC) {
        let (width, height) = self.area;
        let (pictures, real) = (self.pictures.borrow(), self.real.borrow());
        // SAFETY: promised by the caller; the other canvases are ours.
        unsafe {
            match (pictures.get(&self.at.get()), self.zoom.get(), &*real) {
                (Some(Ok(_)), Some(zoom), Some(real)) => {
                    let (left, top) = (width / 2 - zoom.x, height / 2 - zoom.y);
                    let (w, h) = real.size;
                    let _ = BitBlt(target, left, top, w, h, Some(real.context), 0, 0, SRCCOPY);
                    ExcludeClipRect(target, left, top, left + w, top + h);
                }
                (Some(Ok(picture)), zoom, _) => {
                    let (w, h) = picture.size;
                    // Until the real pixels are there, larger ones have to do.
                    let (left, top, wide, high) = match zoom {
                        Some(Zoom { x, y }) => (width / 2 - x, height / 2 - y, picture.full.0, picture.full.1),
                        None => ((width - w) / 2, (height - h) / 2, w, h),
                    };
                    SetStretchBltMode(target, COLORONCOLOR);
                    let _ = StretchBlt(target, left, top, wide, high, Some(picture.context), 0, 0, w, h, SRCCOPY);
                    ExcludeClipRect(target, left, top, left + wide, top + high);
                }
                _ => {}
            }
            let _ = PatBlt(target, 0, 0, width, height, BLACKNESS);
            let words = match pictures.get(&self.at.get()) {
                None => "Loading...".into(),
                Some(Err(error)) => error.to_string(),
                Some(Ok(_)) => return,
            };
            let mut words = ui::wide(&words);
            words.pop();
            let old = SelectObject(target, self._fonts.normal.into());
            SetTextColor(target, COLORREF(0xFFFFFF));
            SetBkMode(target, TRANSPARENT);
            let mut area = RECT { left: 0, top: 0, right: width, bottom: height };
            DrawTextW(target, &mut words, &mut area, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            SelectObject(target, old);
        }
    }
}

/// Whether the mouse has been moved on purpose while its button was down.
fn is_far(from: POINT, to: POINT) -> bool {
    (from.x - to.x).abs().max((from.y - to.y).abs()) > 4
}
