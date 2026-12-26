#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! InfoShop POS launcher.
//!
//! Starts the bundled MariaDB + PHP servers and shows the Laravel app:
//!   * by default in its own native window (Tauri),
//!   * with `--browser` in the user's default browser.
//!
//! Usage: `infoshop-pos.exe [--root <bundle-folder>] [--browser] [--no-browser]`

mod boot;
mod bootstrap;
mod envfile;
mod layout;
mod servers;
mod storage;
mod tray;
mod util;
mod window;

use std::path::PathBuf;

/// How the application is presented to the user.
enum Mode {
    /// Native window (Tauri).
    Window,
    /// Default browser; `open` controls whether the browser is launched.
    Browser { open: bool },
}

fn main() {
    let mut root: Option<PathBuf> = None;
    let mut mode = Mode::Window;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "--browser" => mode = Mode::Browser { open: true },
            "--no-browser" => mode = Mode::Browser { open: false },
            _ => {}
        }
    }

    if let Err(message) = run(root, mode) {
        fatal(&message);
    }
}

fn run(root: Option<PathBuf>, mode: Mode) -> Result<(), String> {
    // Single instance: one launcher (and one database) per machine.
    if !acquire_single_instance() {
        util::log("another launcher instance is already running - exiting");
        if matches!(mode, Mode::Window) {
            fatal("InfoShop POS is already running.\n\nOpen it from the taskbar tray icon.");
        }
        return Ok(());
    }

    match mode {
        Mode::Window => window::run(root),
        Mode::Browser { open } => {
            let mut started = boot::start(root)?;
            if open {
                util::log(&format!("opening browser at {}", started.url));
                tray::open_browser(&started.url);
            }
            // Runs until the user picks "Quit" in the tray.
            tray::run(&started.url)?;
            started.servers.stop();
            util::log("launcher stopped");
            Ok(())
        }
    }
}

/// Creates a named mutex; `false` when another instance already owns it.
fn acquire_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = util::wide(layout::MUTEX_NAME);
    let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
    if handle.is_null() {
        return true; // can't tell; better to run than to refuse silently
    }
    // The handle is intentionally never closed: it must live as long as the
    // process so the mutex stays owned. Raw Win32 handles have no Drop.
    unsafe { GetLastError() != ERROR_ALREADY_EXISTS }
}

fn fatal(message: &str) {
    util::log(&format!("FATAL: {message}"));
    use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
    let title = util::wide("InfoShop POS - cannot start");
    let body = util::wide(message);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            0x0000_0010, // MB_ICONERROR
        );
    }
}
