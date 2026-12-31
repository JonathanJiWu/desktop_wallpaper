//! The `wallpaper` command for PowerShell and Windows Terminal.

#[cfg(windows)]
fn main() {
    use std::io::{self, IsTerminal, stderr, stdin, stdout};
    use std::sync::atomic::{AtomicBool, Ordering};

    use wallpaper_manager::cli::{Terminal, run};
    use windows::Win32::System::Console::*;

    static CANCEL: AtomicBool = AtomicBool::new(false);

    /// The first Ctrl+C lets a download finish cleanly, the second ends the program.
    unsafe extern "system" fn on_ctrl_c(_: u32) -> windows::core::BOOL {
        (!CANCEL.swap(true, Ordering::Relaxed)).into()
    }

    /// Reads a line without showing it, unless it comes from somewhere else than the keyboard.
    fn read_secret() -> io::Result<String> {
        let (mut line, mut mode) = (String::new(), CONSOLE_MODE(0));
        // SAFETY: plain calls. They fail if the input isn't a console, and then there is nothing to hide.
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE).ok().filter(|input| GetConsoleMode(*input, &mut mode).is_ok());
            if let Some(input) = input {
                let _ = SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT);
            }
            let result = stdin().read_line(&mut line);
            if let Some(input) = input {
                let _ = SetConsoleMode(input, mode);
            }
            result.map(|_| line)
        }
    }

    // SAFETY: the handler only touches an atomic.
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl_c), true) };
    let args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let (out, err) = (&mut stdout(), &mut stderr());
    let interactive = out.is_terminal();
    let mut terminal = Terminal { interactive, out, err, read_secret: &read_secret, cancel: &CANCEL };
    std::process::exit(run(&args, wallpaper_manager::win::app(), &mut terminal));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Wallpaper Manager is for Windows.");
}
