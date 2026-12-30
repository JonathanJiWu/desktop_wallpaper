//! The background process: an icon next to the clock and a timer.

use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::time::{Duration, Instant};

use wallpaper_manager::app::App;
use wallpaper_manager::store::State;
use wallpaper_manager::win::{CHANGED, TRAY_CLASS};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::{LIM_SMALL, LoadIconMetric};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use crate::ui::{self, Claim, Handler};

/// What the icon sends when it is clicked.
const ICON_EVENT: u32 = WM_APP + 2;

/// The icon was chosen with the keyboard. Missing from the bindings.
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

const OPEN: usize = 1;
const NEXT: usize = 2;
const PREVIOUS: usize = 3;
const TOGGLE: usize = 4;
const EXIT: usize = 5;

/// When to make sure that every monitor has the right wallpaper.
///
/// If one comes or goes, others are often about to, and Windows needs some time until it shows
/// everything the way it wants. So the first look is a bit later, and there is a second one.
#[derive(Default)]
struct Looks(Cell<[Option<Instant>; 2]>);

impl Looks {
    fn plan(&self, first: Instant) {
        self.0.set([Some(first), Some(first + Duration::from_secs(15))]);
    }

    /// Whether it is time for one of them, which then counts as done.
    fn take(&self, now: Instant) -> bool {
        let looks = self.0.get();
        self.0.set(looks.map(|look| look.filter(|look| *look > now)));
        self.0.get() != looks
    }

    /// How long it is until the next one.
    fn rest(&self, now: Instant) -> Option<Duration> {
        let next = self.0.get().into_iter().flatten().min()?;
        Some(next.saturating_duration_since(now))
    }
}

struct Tray {
    app: &'static App<'static>,
    window: HWND,
    /// Sent to everyone when Explorer has been restarted and lost all icons.
    taskbar_created: u32,
    tip: RefCell<String>,
    /// Whether the icon is there, and how many more attempts to make if it isn't.
    shown: Cell<bool>,
    tries: Cell<u32>,
    last_attempt: Cell<u64>,
    looks: Looks,
    /// Set while something is done that has to do with the desktop. Windows may deliver messages in
    /// the middle of that. Acting on them could mean waiting for a lock that this thread holds
    /// itself.
    busy: Cell<bool>,
    /// Set if there were any.
    missed: Cell<bool>,
}

pub fn run(app: &'static App<'static>) -> Result<()> {
    let Some(_claim) = Claim::new(w!(r"Local\WallpaperManagerTray")) else { return Ok(()) };
    // Never shown, but an ordinary window: message-only windows don't get to hear about
    // Explorer or about the computer waking up.
    let window = ui::create_window::<Tray>(TRAY_CLASS, ui::TITLE, WS_OVERLAPPED, None)?;
    // SAFETY: registers a name.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let tray = Tray {
        app,
        window,
        taskbar_created,
        tip: RefCell::default(),
        shown: Cell::new(false),
        tries: Cell::new(12),
        last_attempt: Cell::new(0),
        looks: Looks::default(),
        busy: Cell::new(false),
        missed: Cell::new(false),
    };
    ui::set_handler(window, &tray);
    tray.update_icon(NIM_ADD);
    tray.looks.plan(Instant::now());
    tray.alone(|| tray.keep_time());
    // The window shows whether there is a tray icon.
    app.system.announce();
    ui::run_messages(None);
    app.system.announce();
    Ok(())
}

impl Handler for Tray {
    fn message(&self, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match message {
            CHANGED | WM_TIMER | WM_TIMECHANGE | WM_POWERBROADCAST => self.alone(|| self.keep_time()),
            // A monitor has been plugged in, unplugged or turned.
            WM_DISPLAYCHANGE => {
                let pause = Duration::from_secs(2);
                self.looks.plan(Instant::now() + pause);
                self.set_timer(Some(pause));
            }
            // The low half of lparam is what happened to the icon; wparam is where.
            ICON_EVENT => match lparam.0 as u32 & 0xFFFF {
                NIN_SELECT | NIN_KEYSELECT => self.alone(|| self.command(OPEN)),
                WM_CONTEXTMENU => self.show_menu(wparam.0 as i16, (wparam.0 >> 16) as i16),
                _ => {}
            },
            WM_DESTROY => {
                self.update_icon(NIM_DELETE);
                // SAFETY: ends the message loop.
                unsafe { PostQuitMessage(0) };
            }
            _ if message == self.taskbar_created => self.update_icon(NIM_ADD),
            // WM_POWERBROADCAST and WM_CLOSE need the default answer as well.
            _ => return None,
        }
        (message != WM_POWERBROADCAST).then_some(LRESULT(0))
    }
}

impl Tray {
    /// Does something unless something else is being done. In that case, there will be another look
    /// at the clock and the settings afterwards.
    fn alone(&self, action: impl FnOnce()) {
        if self.busy.replace(true) {
            return self.missed.set(true);
        }
        action();
        self.busy.set(false);
        if self.missed.take() {
            // SAFETY: a message without pointers to our own window.
            let _ = unsafe { PostMessageW(Some(self.window), CHANGED, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Changes the wallpaper if it is time, and sets the timer for the next look at the clock.
    fn keep_time(&self) {
        let disturbed = self.looks.take(Instant::now());
        let rest = self.app.keep_time(&self.last_attempt, disturbed).map(Duration::from_secs);
        let mut retry = None;
        if !self.shown.get() && self.tries.get() > 0 {
            // The taskbar can be too busy for new icons just after the user has signed in.
            self.tries.set(self.tries.get() - 1);
            self.update_icon(NIM_ADD);
            retry = Some(Duration::from_secs(10));
        }
        // The next look may have been planned only now, by a message in the middle of all that.
        self.set_timer([rest, retry, self.looks.rest(Instant::now())].into_iter().flatten().min());
        // SAFETY: the working set is only trimmed, not limited. Nothing happens until then, so let
        // Windows use the memory for something else.
        let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };

        let news = match (self.app.store.load(), self.app.due()) {
            (Err(error), _) => error.to_string(),
            (Ok((_, State { problem: Some(problem), .. })), _) => problem,
            (_, Some(due)) => format!("Next change {}", self.app.system.time_text(due)),
            (Ok((settings, _)), None) if settings.slideshow => "No wallpapers yet".into(),
            _ => "Paused".into(),
        };
        let tip = format!("Wallpaper Manager\n{news}");
        if self.tip.replace(tip.clone()) != tip {
            self.update_icon(NIM_MODIFY);
        }
    }

    fn set_timer(&self, rest: Option<Duration>) {
        // SAFETY: the timer of our own window.
        unsafe {
            match rest {
                // Never too early, or there would be nothing to do yet.
                Some(rest) => _ = SetTimer(Some(self.window), 1, rest.as_millis() as u32 + 1, None),
                None => _ = KillTimer(Some(self.window), 1),
            }
        }
    }

    fn update_icon(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut icon = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP,
            uCallbackMessage: ICON_EVENT,
            ..Default::default()
        };
        icon.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // The last element stays zero.
        let room = icon.szTip.len() - 1;
        for (target, unit) in icon.szTip[..room].iter_mut().zip(self.tip.borrow().encode_utf16()) {
            *target = unit;
        }
        // SAFETY: the struct is complete for all of these actions.
        unsafe {
            icon.hIcon = LoadIconMetric(Some(ui::instance()), ui::ICON, LIM_SMALL).unwrap_or_default();
            let done = Shell_NotifyIconW(action, &icon).as_bool();
            if action == NIM_ADD {
                self.shown.set(done);
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &icon);
            }
            let _ = DestroyIcon(icon.hIcon);
        }
    }

    fn show_menu(&self, x: i16, y: i16) {
        if self.busy.get() {
            // Everything else would have to wait until the menu is closed.
            return;
        }
        let toggle = if self.app.settings().slideshow { w!("&Pause slideshow") } else { w!("&Resume slideshow") };
        // SAFETY: the menu exists until it is destroyed at the end.
        let choice = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (id, text) in [
                (OPEN, w!("&Open Wallpaper Manager")),
                (0, PCWSTR::null()),
                (NEXT, w!("&Next wallpaper")),
                (PREVIOUS, w!("Pre&vious wallpaper")),
                (TOGGLE, toggle),
                (0, PCWSTR::null()),
                (EXIT, w!("E&xit")),
            ] {
                let _ = AppendMenuW(menu, if id == 0 { MF_SEPARATOR } else { MF_STRING }, id, text);
            }
            let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
            // Without this, the menu wouldn't close when the user clicks elsewhere.
            let _ = SetForegroundWindow(self.window);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let choice = TrackPopupMenuEx(menu, flags.0, x.into(), y.into(), self.window, None);
            // Without this, the menu would disappear at once the next time it is opened. So says
            // the documentation of TrackPopupMenuEx, and so it is.
            let _ = PostMessageW(Some(self.window), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            choice.0 as usize
        };
        self.alone(|| self.command(choice));
    }

    /// There is no good place to show errors here. The tip of the icon mentions lasting ones.
    fn command(&self, id: usize) {
        let _ = match id {
            OPEN => self.app.system.open_window(),
            NEXT => self.app.next(),
            PREVIOUS => self.app.previous(),
            TOGGLE if self.app.settings().slideshow => self.app.stop(),
            TOGGLE => self.app.start(),
            EXIT => {
                // SAFETY: our own window.
                let _ = unsafe { DestroyWindow(self.window) };
                Ok(())
            }
            _ => Ok(()),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_looks_at_the_monitors_happen_in_time_whatever_comes_in_between() {
        let (looks, start) = (Looks::default(), Instant::now());
        let after = |seconds| start + Duration::from_secs(seconds);
        assert_eq!((looks.take(start), looks.rest(start)), (false, None));
        looks.plan(after(2));
        assert!(!looks.take(after(1)), "another message came first");
        assert_eq!(looks.rest(after(1)), Some(Duration::from_secs(1)));
        assert!(looks.take(after(2)));
        assert!(!looks.take(after(2)), "that was announced, which leads to another look at the clock");
        assert_eq!(looks.rest(after(3)), Some(Duration::from_secs(14)));
        // Another monitor comes.
        looks.plan(after(10));
        assert_eq!(looks.rest(after(8)), Some(Duration::from_secs(2)));
        assert!(looks.take(after(60)), "the computer was asleep");
        assert_eq!((looks.take(after(61)), looks.rest(after(61))), (false, None));
    }
}
