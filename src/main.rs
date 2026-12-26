#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! InfoShop POS launcher.
//!
//! Starts the bundled MariaDB + PHP servers and opens the Laravel app in the
//! user's default browser. A tray icon provides "Open InfoShop" and "Quit".
//!
//! Usage: `infoshop-pos.exe [--root <bundle-folder>] [--no-browser]`

mod bootstrap;
mod envfile;
mod layout;
mod servers;
mod tray;
mod util;

use layout::Layout;
use std::path::PathBuf;

fn main() {
    let mut root: Option<PathBuf> = None;
    let mut open_browser = true;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = args.next().map(PathBuf::from),
            "--no-browser" => open_browser = false,
            _ => {}
        }
    }

    match run(root, open_browser) {
        Ok(()) => {}
        Err(message) => {
            fatal(&message);
        }
    }
}

fn run(root: Option<PathBuf>, open_browser: bool) -> Result<(), String> {
    let layout = Layout::resolve(root)?;
    std::fs::create_dir_all(&layout.logs_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.logs_dir.display()))?;
    util::init_log(&layout.logs_dir.join("launcher.log"));
    util::log("launcher starting");

    layout.validate()?;

    // Single instance: one launcher (and one database) per machine.
    if !acquire_single_instance() {
        util::log("another launcher instance is already running - exiting");
        return Ok(());
    }

    let db_port = util::free_port()?;
    let http_port = util::free_port()?;

    envfile::write_my_ini(&layout, db_port)?;
    envfile::write_env(&layout, db_port, http_port)?;

    if layout.dev_mode {
        bootstrap::ensure_built_assets(&layout);
        bootstrap::init_datadir(&layout)?;
    }

    let mut servers = servers::Servers::start(&layout, db_port, http_port)?;

    if layout.dev_mode {
        bootstrap::ensure_database(&layout, db_port, http_port)?;
    }

    let url = format!("http://127.0.0.1:{http_port}");

    util::log(&format!("opening browser at {url}"));
    if open_browser {
        tray::open_browser(&url);
    }

    // Ctrl+C / console close keeps a clean shutdown when a console is attached.
    let tray_result = tray::run(&url);
    servers.stop();
    tray_result?;

    util::log("launcher stopped");
    Ok(())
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
