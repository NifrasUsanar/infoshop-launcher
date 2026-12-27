//! Native front-end: the application runs in its own Tauri window.
//!
//! A small splash window is shown while MariaDB and PHP start; afterwards the
//! main window opens on the local URL. Closing the window hides it to the
//! tray, the tray offers "Open InfoShop", "Open in Browser", "Till setup" and
//! "Quit".
//!
//! The till setup is a second window: it shows whether this installation is
//! the master or a client, and lets a client register itself with a master.

use crate::layout::Layout;
use crate::pos::{PosConfig, PosMode};
use crate::servers::Servers;
use crate::util::{self, wide};
use crate::{boot, pos, registration, tray, wizard};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

pub(crate) struct AppState {
    pub(crate) servers: Mutex<Option<Servers>>,
    pub(crate) url: Mutex<Option<String>>,
    pub(crate) layout: Mutex<Option<Layout>>,
    /// The port the database listens on.
    pub(crate) db_port: Mutex<Option<u16>>,
    /// The port the application serves on.
    pub(crate) http_port: Mutex<Option<u16>>,
    /// The heartbeat that keeps a till in step with its master.
    pub(crate) sync: Mutex<Option<boot::SyncThread>>,
}

/// What the till setup window shows.
#[derive(Serialize)]
pub struct TillStatus {
    mode: String,
    master_url: String,
    client_id: String,
    /// The token this till proves itself with.
    token: String,
    register_no: Option<u64>,
    store_id: Option<u64>,
    till_name: String,
    ready: bool,
    /// The address the tills of the shop reach this master at.
    lan_address: String,
    /// The port this installation serves on.
    port: u16,
}

/// Runs the application until the user quits from the tray.
pub fn run(root: Option<PathBuf>, open_setup: bool) -> Result<(), String> {
    let boot_root = root.clone();
    let layout = Layout::resolve(root).ok();

    // The log starts before anything else, so the first steps are in it too.
    if let Some(layout) = layout.as_ref() {
        util::init_log(&layout.logs_dir.join("launcher.log"));
    }

    // Has this installation already chosen whether it is the master or a
    // till? A missing choice means the wizard has to ask.
    let mode_chosen = layout
        .as_ref()
        .map(|layout| PosConfig::load(&layout.pos_config_path()).mode_chosen)
        .unwrap_or(false);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main_window(app);
        }))
        .manage(AppState {
            servers: Mutex::new(None),
            url: Mutex::new(None),
            layout: Mutex::new(layout.clone()),
            db_port: Mutex::new(None),
            http_port: Mutex::new(None),
            sync: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            till_status,
            register_till,
            set_till_mode,
            forget_master,
            restart_app,
            test_connection,
            sync_now,
            open_till_setup,
            wizard::wizard_info,
            wizard::wizard_finish_master,
            wizard::wizard_connect
        ])
        .setup(move |app| {
            build_tray(app.handle())?;

            if open_setup {
                open_setup_window(app.handle());
            }

            // A fresh installation has not chosen yet whether it is the master
            // or a till. The wizard asks.
            if !mode_chosen {
                wizard::open(app.handle());
            }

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
        if let Ok(mut guard) = state.db_port.lock() {
            *guard = Some(started.db_port);
        }
        if let Ok(mut guard) = state.http_port.lock() {
            *guard = Some(started.http_port);
        }
        if let Ok(mut guard) = state.servers.lock() {
            *guard = Some(started.servers);
        }
        // The heartbeat has to outlive this function: it lives as long as the
        // launcher runs.
        if let Ok(mut guard) = state.sync.lock() {
            *guard = started.sync;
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
    let sync = MenuItem::with_id(app, "sync", "Sync with the master now", true, None::<&str>)?;
    let setup = MenuItem::with_id(app, "setup", "Till setup...", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &open_browser, &sync, &setup, &quit])?;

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
            "setup" => open_setup_window(app),
            "sync" => sync_now_in_background(app),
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

/// Opens (or shows) the till setup window.
fn open_setup_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    util::log("the till setup window is opening");

    let _ = WebviewWindowBuilder::new(app, "setup", WebviewUrl::App("setup.html".into()))
        .title("InfoShop POS - till setup")
        .inner_size(580.0, 660.0)
        .resizable(false)
        .center()
        .build();
}

fn current_url(app: &AppHandle) -> Option<String> {
    app.try_state::<AppState>()
        .and_then(|state| state.url.lock().ok().and_then(|url| url.clone()))
}

fn stop_servers(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        // The heartbeat stops before the database goes away.
        if let Ok(mut guard) = state.sync.lock() {
            if let Some(mut sync) = guard.take() {
                util::log("stopping the sync heartbeat");
                sync.stop();
            }
        }

        if let Ok(mut guard) = state.servers.lock() {
            if let Some(mut servers) = guard.take() {
                util::log("stopping servers");
                servers.stop();
            }
        }
    }
}

/// Runs one sync round in the background and shows what it did.
fn sync_now_in_background(app: &AppHandle) {
    let handle = app.clone();

    std::thread::spawn(move || {
        let message = sync_round(&handle, true);
        show_message("InfoShop POS - sync", &message);
    });
}

/// Runs one sync round and returns what it did.
fn sync_round(app: &AppHandle, force: bool) -> String {
    let Some(layout) = app
        .try_state::<AppState>()
        .and_then(|state| state.layout.lock().ok().and_then(|layout| layout.clone()))
    else {
        return "The launcher is not ready yet.".to_string();
    };

    let db_port = app
        .try_state::<AppState>()
        .and_then(|state| state.db_port.lock().ok().and_then(|port| *port))
        .unwrap_or(0);

    let http_port = app
        .try_state::<AppState>()
        .and_then(|state| state.http_port.lock().ok().and_then(|port| *port))
        .unwrap_or(0);

    let config = PosConfig::load(&layout.pos_config_path());

    boot::run_sync(&layout, db_port, http_port, &config, force)
}

/// Shows a message in a box of the operating system.
fn show_message(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;

    let title = wide(title);
    let body = wide(body);

    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            0x0000_0040, // MB_ICONINFORMATION
        );
    }
}

// ---------------------------------------------------------------- till setup

/// The path of the till configuration.
pub(crate) fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.try_state::<AppState>()
        .and_then(|state| state.layout.lock().ok().and_then(|layout| layout.clone()))
        .map(|layout| layout.pos_config_path())
        .ok_or("The launcher is not ready yet.".to_string())
}

/// The current state of this till.
#[tauri::command]
fn till_status(app: AppHandle) -> Result<TillStatus, String> {
    let path = config_path(&app)?;
    let config = PosConfig::load(&path);

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(status_of(&config, port))
}

fn status_of(config: &PosConfig, port: u16) -> TillStatus {
    TillStatus {
        mode: config.mode.as_str().to_string(),
        master_url: config.master_url.clone().unwrap_or_default(),
        client_id: config.client_id.clone().unwrap_or_default(),
        token: config.client_token.clone().unwrap_or_default(),
        register_no: config.register_no,
        store_id: config.store_id,
        till_name: config.till_name.clone().unwrap_or_default(),
        ready: config.is_ready(),
        lan_address: util::lan_address(port),
        port,
    }
}

/// The port the application serves on right now.
pub(crate) fn serving_port(app: &AppHandle) -> Option<u16> {
    app.try_state::<AppState>()
        .and_then(|state| state.http_port.lock().ok().and_then(|port| *port))
}

/// Registers this till with a master.
#[tauri::command]
async fn register_till(
    app: AppHandle,
    master_url: String,
    till_name: String,
    email: String,
    password: String,
) -> Result<TillStatus, String> {
    let path = config_path(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        let mut config = PosConfig::load(&path);

        // A till that already knows its id keeps it, so its invoice numbers
        // survive a reinstall.
        let known = config.client_id.clone();

        let registered = registration::register(
            &master_url,
            &till_name,
            &email,
            &password,
            known.as_deref(),
        )?;

        registration::apply(&mut config, &master_url, &registered, &till_name);
        config.save(&path)?;

        util::log(&format!(
            "till registered at {master_url} as {} in {}",
            registered.client_id, registered.store_name
        ));

        let port = config.http_port.unwrap_or(pos::MASTER_HTTP_PORT);

        Ok::<TillStatus, String>(status_of(&config, port))
    })
    .await
    .map_err(|e| format!("The till setup failed: {e}"))?
}

/// Makes this installation a master or a client.
#[tauri::command]
fn set_till_mode(app: AppHandle, mode: String) -> Result<TillStatus, String> {
    let path = config_path(&app)?;
    let mut config = PosConfig::load(&path);

    config.mode = PosMode::parse(&mode);
    config.save(&path)?;

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(status_of(&config, port))
}

/// Forgets the master: this installation becomes a master again.
#[tauri::command]
fn forget_master(app: AppHandle) -> Result<TillStatus, String> {
    let path = config_path(&app)?;
    let mut config = PosConfig::load(&path);

    config.reset();
    config.save(&path)?;

    util::log("the master was forgotten - this installation is a master again");

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(status_of(&config, port))
}

/// Starts the launcher again, so a new till configuration takes effect.
#[tauri::command]
fn restart_app(app: AppHandle) -> Result<(), String> {
    stop_servers(&app);

    // Hand the single-instance lock over, or the new instance would refuse to
    // start.
    crate::release_single_instance();

    let exe = std::env::current_exe().map_err(|e| format!("cannot find the launcher: {e}"))?;

    std::process::Command::new(exe)
        .spawn()
        .map_err(|e| format!("cannot restart InfoShop: {e}"))?;

    app.exit(0);
    Ok(())
}

/// Opens the till setup window, so the values can be corrected.
#[tauri::command]
fn open_till_setup(app: AppHandle) -> Result<(), String> {
    open_setup_window(&app);
    Ok(())
}

/// Asks the master whether this till can talk to it.
#[tauri::command]
fn test_connection(app: AppHandle) -> Result<pos::ConnectionReport, String> {
    let path = config_path(&app)?;
    let config = PosConfig::load(&path);

    Ok(pos::test_connection(&config))
}

/// Runs one sync round now.
#[tauri::command]
async fn sync_now(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || sync_round(&app, true))
        .await
        .map_err(|e| format!("The sync failed: {e}"))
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

/// Silences the unused import warning when the till setup is not used.
#[allow(dead_code)]
fn _unused() {
    let _ = pos::PosConfig::default();
}
