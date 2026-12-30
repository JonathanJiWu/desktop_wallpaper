//! The `wallpaper` command for PowerShell and Windows Terminal.

#[cfg(windows)]
fn main() {
    use std::io::{IsTerminal, stderr, stdout};
    use std::sync::atomic::{AtomicBool, Ordering};

    use wallpaper_manager::cli::{Terminal, run};
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    static CANCEL: AtomicBool = AtomicBool::new(false);

    /// The first Ctrl+C lets a download finish cleanly, the second ends the program.
    unsafe extern "system" fn on_ctrl_c(_: u32) -> windows::core::BOOL {
        (!CANCEL.swap(true, Ordering::Relaxed)).into()
    }

    // SAFETY: the handler only touches an atomic.
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl_c), true) };
    let args: Vec<String> = std::env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let code = wallpaper_manager::win::with_app(|app| {
        let (out, err) = (&mut stdout(), &mut stderr());
        run(&args, app, &mut Terminal { interactive: out.is_terminal(), out, err, cancel: &CANCEL })
    });
    std::process::exit(code);
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Wallpaper Manager is for Windows.");
}
