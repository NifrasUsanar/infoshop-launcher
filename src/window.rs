//! Native front-end: the application runs in its own Tauri window.
//!
//! A small splash window is shown while MariaDB and PHP start; afterwards the
//! main window opens on the local URL. Closing the window hides it to the
//! tray, the tray offers "Open InfoShop", "Open in Browser" and "Quit".

use crate::servers::Servers;
use crate::util::{self, wide};
use crate::{boot, tray};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

struct AppState {
    servers: Mutex<Option<Servers>>,
    url: Mutex<Option<String>>,
}

/// Runs the application until the user quits from the tray.
pub fn run(root: Option<PathBuf>) -> Result<(), String> {
    let boot_root = root.clone();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .manage(AppState {
            servers: Mutex::new(None),
            url: Mutex::new(None),
        })
        .setup(move |app| {
            build_tray(app.handle())?;

            // Starting MariaDB takes a few seconds: boot off the main thread
            // so the splash window stays responsive.
            let handle = app.handle().clone();
            let root = boot_root.clone();
            std::thread::spawn(move || {
                if let Err(message) = start_app(&handle, root) {
                    fatal(&handle, &message);
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    // The close button only hides the window; the tray keeps
                    // the launcher (and its servers) alive.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("failed to initialise the InfoShop window");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            stop_servers(app);
        }
    });

    util::log("launcher stopped");
    Ok(())
}

/// Starts the servers and opens the application window.
fn start_app(app: &AppHandle, root: Option<PathBuf>) -> Result<(), String> {
    let splash = WebviewWindowBuilder::new(app, "splash", WebviewUrl::App("index.html".into()))
        .title("InfoShop POS")
        .inner_size(420.0, 240.0)
        .resizable(false)
        .center()
        .build()
        .map_err(|e| format!("cannot open the splash window: {e}"))?;

    let failure = |message: String| -> Result<(), String> {
        let _ = splash.close();
        Err(message)
    };

    let started = match boot::start(root) {
        Ok(started) => started,
        Err(message) => return failure(message),
    };

    let url = started.url.clone();
    let parsed = url
        .parse()
        .map_err(|e| format!("cannot build the application url: {e}"))?;
    let local_origin = url.clone();

    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut guard) = state.url.lock() {
            *guard = Some(url.clone());
        }
        if let Ok(mut guard) = state.servers.lock() {
            *guard = Some(started.servers);
        }
    }

    util::log(&format!("opening application window at {url}"));
    let window = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
        .title("InfoShop POS")
        .inner_size(1280.0, 800.0)
        .min_inner_size(1024.0, 700.0)
        .maximized(true)
        .on_navigation(move |target| {
            if target.as_str().starts_with(&local_origin) {
                return true;
            }
            // Off-site links (help pages, payment gateways, ...) open in the
            // user's default browser instead of replacing the app.
            if target.scheme() == "http" || target.scheme() == "https" {
                tray::open_browser(target.as_str());
            }
            false
        })
        .on_new_window(|target, _features| {
            // `target="_blank"` (e.g. the WhatsApp receipt link): WebView2 blocks
            // new windows by default, so route them to the system browser.
            tray::open_browser(target.as_str());
            tauri::webview::NewWindowResponse::Deny
        })
        .build();

    if let Err(error) = window {
        let _ = splash.close();
        return Err(format!("cannot open the application window: {error}"));
    }

    let _ = splash.close();
    util::log("application window ready");
    Ok(())
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open InfoShop", true, None::<&str>)?;
    let open_browser = MenuItem::with_id(app, "open-browser", "Open in Browser", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &open_browser, &quit])?;

    let mut tray_icon = TrayIconBuilder::with_id("infoshop-tray")
        .tooltip("InfoShop POS - running")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main_window(app),
            "open-browser" => {
                if let Some(url) = current_url(app) {
                    tray::open_browser(&url);
                }
            }
            "quit" => {
                util::log("quit requested from the tray");
                stop_servers(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray_icon = tray_icon.icon(icon.clone());
    }

    tray_icon.build(app)?;
    Ok(())
}

fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn current_url(app: &AppHandle) -> Option<String> {
    app.try_state::<AppState>()
        .and_then(|state| state.url.lock().ok().and_then(|url| url.clone()))
}

fn stop_servers(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut guard) = state.servers.lock() {
            if let Some(mut servers) = guard.take() {
                util::log("stopping servers");
                servers.stop();
            }
        }
    }
}

/// Shows a blocking error box and closes the application.
fn fatal(app: &AppHandle, message: &str) {
    util::log(&format!("FATAL: {message}"));
    use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
    let title = wide("InfoShop POS - cannot start");
    let body = wide(message);
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            0x0000_0010, // MB_ICONERROR
        );
    }
    stop_servers(app);
    app.exit(1);
}
