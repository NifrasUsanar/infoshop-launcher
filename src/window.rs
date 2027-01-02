//! Native front-end: the application runs in its own Tauri window.
//!
//! A small splash window is shown while MariaDB and PHP start; afterwards the
//! main window opens on the local URL. Closing the window hides it to the
//! tray, the tray offers "Open InfoShop", "Open in Browser", "Setup..." and
//! "Quit" (and "Sync with the master now" on a counter).
//!
//! There is one setup window (`ui/setup.html`): it asks on the first run
//! whether this computer is the master or a counter, and afterwards shows the
//! role, the connection of a counter and the way to change both.

use crate::layout::Layout;
use crate::pos::{self, PosConfig, PosMode};
use crate::registration::{self, Claim};
use crate::servers::Servers;
use crate::setupcode;
use crate::update;
use crate::util::{self, wide};
use crate::{boot, bootstrap, Mode};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{IsMenuItem, Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

/// The id of the tray icon, so it can be rebuilt when the role changes.
const TRAY_ID: &str = "infoshop-tray";

pub(crate) struct AppState {
    pub(crate) servers: Mutex<Option<Servers>>,
    pub(crate) url: Mutex<Option<String>>,
    pub(crate) layout: Mutex<Option<Layout>>,
    /// The port the database listens on.
    pub(crate) db_port: Mutex<Option<u16>>,
    /// The port the application serves on.
    pub(crate) http_port: Mutex<Option<u16>>,
    /// The heartbeat that keeps a counter in step with its master.
    pub(crate) sync: Mutex<Option<boot::SyncThread>>,
    /// The daily local backup check.
    pub(crate) backup: Mutex<Option<boot::BackupThread>>,
    /// Is the application shown in the user's browser rather than its own window?
    pub(crate) browser: bool,
}

/// What this computer is and how a counter is connected.
#[derive(Serialize)]
pub struct SetupState {
    /// Has the role ever been chosen? A fresh installation has not.
    pub chosen: bool,
    /// "master" or "client".
    pub mode: String,
    pub master_url: String,
    pub counter_name: String,
    pub client_id: String,
    pub register_no: Option<u64>,
    pub store_id: Option<u64>,
    /// The address the counters of the shop reach this machine at.
    pub shop_url: String,
    /// The timezone of the shop (IANA name, e.g. `Asia/Colombo`).
    pub timezone: String,
    /// Where the data lives: "sqlite" or "mysql".
    pub db_storage: String,
    /// Does this package include the MariaDB server?
    pub mariadb_available: bool,
    /// The port this installation serves on.
    pub port: u16,
    /// Does the certificate of an HTTPS master have to be trusted?
    pub verify_tls: bool,
    /// Is a counter able to talk to its master?
    pub ready: bool,
    /// The Laravel app version installed in the bundle.
    pub app_version: String,
    /// The launcher binary version.
    pub launcher_version: String,
}

/// The counter setup window, as the overview header shows it.
#[derive(Serialize)]
pub struct CounterStatus {
    mode: String,
    master_url: String,
    client_id: String,
    /// The token this counter proves itself with.
    token: String,
    register_no: Option<u64>,
    store_id: Option<u64>,
    counter_name: String,
    ready: bool,
    /// The address the counters of the shop reach this master at.
    lan_address: String,
    /// The timezone of the shop (IANA name, e.g. `Asia/Colombo`).
    timezone: String,
    /// The port this installation serves on.
    port: u16,
    /// Does the certificate of an HTTPS master have to be trusted?
    verify_tls: bool,
}

/// Runs the application until the user quits from the tray.
pub fn run(root: Option<PathBuf>, open_setup: bool, presentation: Mode) -> Result<(), String> {
    let boot_root = root.clone();
    let layout = Layout::resolve(root).ok();

    // The log starts before anything else, so the first steps are in it too.
    if let Some(layout) = layout.as_ref() {
        util::init_log(&layout.logs_dir.join("launcher.log"));
    }

    // The certificate setting of the master: the calls the launcher makes on
    // its own have to know about it too.
    if let Some(layout) = layout.as_ref() {
        PosConfig::load(&layout.pos_config_path()).sync_tls_setting();
    }

    let browser = matches!(presentation, Mode::Browser { .. });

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
            backup: Mutex::new(None),
            browser,
        })
        .invoke_handler(tauri::generate_handler![
            setup_state,
            finish_master,
            save_timezone,
            save_storage,
            switch_role,
            apply_setup_code,
            save_connection,
            counter_status,
            register_counter,
            list_counters,
            forget_master,
            restart_app,
            test_connection,
            sync_now,
            fresh_resync,
            reset_installation,
            open_counter_setup,
            check_launcher_update,
            install_launcher_update
        ])
        .setup(move |app| {
            build_tray(app.handle())?;

            if open_setup {
                open_setup_window(app.handle());
            }

            // Starting MariaDB takes a few seconds: boot off the main thread
            // so the splash window stays responsive.
            let handle = app.handle().clone();
            let root = boot_root.clone();
            std::thread::spawn(move || {
                if let Err(message) = start_app(&handle, root, presentation) {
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

    app.run(|app, event| match event {
        // Closing the last window (the splash in browser mode, or the setup
        // window before the application is open) must not stop the servers:
        // the tray keeps the launcher alive until "Quit" is picked.
        RunEvent::ExitRequested { api, code, .. } => {
            if code.is_none() {
                // The tray keeps the launcher alive until "Quit" is picked.
                api.prevent_exit();
            } else {
                // Windows is shutting down or the app is exiting for good:
                // stop the servers safely before the process disappears.
                stop_servers(app);
            }
        }
        RunEvent::Exit => stop_servers(app),
        _ => {}
    });

    util::log("launcher stopped");
    Ok(())
}

/// Starts the servers and shows the application (or the setup on a first run).
fn start_app(app: &AppHandle, root: Option<PathBuf>, presentation: Mode) -> Result<(), String> {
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
        // The heartbeats have to outlive this function: they live as long as
        // the launcher runs.
        if let Ok(mut guard) = state.sync.lock() {
            *guard = started.sync;
        }
        if let Ok(mut guard) = state.backup.lock() {
            *guard = started.backup;
        }
    }

    // A fresh installation has not chosen its role yet: the setup window asks,
    // and the application stays closed until it is finished.
    if !started.pos.mode_chosen {
        util::log("the setup is not finished - the application is not opened yet");
        let _ = splash.eval(
            "var label = document.getElementById('label');\
             if (label) { label.textContent = 'Finish the setup to start InfoShop'; }",
        );
        open_setup_window(app);
        return Ok(());
    }

    match presentation {
        Mode::Window => {
            open_main_window(app, &url, parsed)?;
            let _ = splash.close();
            util::log("application window ready");
        }
        Mode::Browser { open } => {
            if open {
                util::log(&format!("opening browser at {url}"));
                util::open_browser(&url);
            }
            let _ = splash.close();
        }
    }

    Ok(())
}

/// Opens the application window on the local URL.
fn open_main_window(app: &AppHandle, url: &str, parsed: tauri::Url) -> Result<(), String> {
    let local_origin = url.to_string();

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
                util::open_browser(target.as_str());
            }
            false
        })
        .on_new_window(|target, _features| {
            // `target="_blank"` (e.g. the WhatsApp receipt link): WebView2 blocks
            // new windows by default, so route them to the system browser.
            util::open_browser(target.as_str());
            tauri::webview::NewWindowResponse::Deny
        })
        .build();

    window
        .map(|_| ())
        .map_err(|error| format!("cannot open the application window: {error}"))
}

// ------------------------------------------------------------------- the tray

/// The items of the tray menu, as (id, label).
///
/// A master has nothing to sync with, so it gets no "Sync" item.
pub(crate) fn tray_entries(config: &PosConfig) -> Vec<(&'static str, &'static str)> {
    let mut items: Vec<(&'static str, &'static str)> = vec![
        ("open", "Open InfoShop"),
        ("open-browser", "Open in Browser"),
    ];

    if config.mode == PosMode::Client {
        items.push(("sync", "Sync with the master now"));
    }

    items.push(("setup", "Setup..."));
    items.push(("quit", "Quit"));

    items
}

/// The tray tooltip: what this computer is.
pub(crate) fn tray_tooltip(config: &PosConfig) -> String {
    if !config.mode_chosen {
        return "InfoShop POS - setup needed".to_string();
    }

    match config.mode {
        PosMode::Master => "InfoShop POS - the shop's server".to_string(),
        PosMode::Client => {
            let name = config
                .counter_name
                .clone()
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Counter".to_string());

            match config
                .master_url
                .clone()
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty())
            {
                Some(url) => format!("InfoShop POS - {name} of {url}"),
                None => format!("InfoShop POS - {name}, not connected yet"),
            }
        }
    }
}

/// Windows tray tips are short: keep it one line.
fn short_tip(tip: String) -> String {
    tip.chars().take(120).collect()
}

fn build_menu(app: &AppHandle, config: &PosConfig) -> tauri::Result<Menu<tauri::Wry>> {
    let mut items: Vec<MenuItem<tauri::Wry>> = Vec::new();

    for (id, label) in tray_entries(config) {
        items.push(MenuItem::with_id(app, id, label, true, None::<&str>)?);
    }

    let references: Vec<&dyn IsMenuItem<tauri::Wry>> = items
        .iter()
        .map(|item| item as &dyn IsMenuItem<tauri::Wry>)
        .collect();

    Menu::with_items(app, &references)
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let config = config_of(app).map(|(_, config)| config).unwrap_or_default();
    let menu = build_menu(app, &config)?;

    let mut tray_icon = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip(short_tip(tray_tooltip(&config)))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main_window(app),
            "open-browser" => {
                if let Some(url) = current_url(app) {
                    util::open_browser(&url);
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

/// Rebuilds the tray menu and tooltip from the saved configuration, so the
/// tray never contradicts the setup window.
fn refresh_tray(app: &AppHandle) {
    let Ok((_, config)) = config_of(app) else {
        return;
    };

    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    match build_menu(app, &config) {
        Ok(menu) => {
            if let Err(error) = tray.set_menu(Some(menu)) {
                util::log(&format!("cannot rebuild the tray menu: {error}"));
            }
        }
        Err(error) => util::log(&format!("cannot build the tray menu: {error}")),
    }

    if let Err(error) = tray.set_tooltip(Some(short_tip(tray_tooltip(&config)))) {
        util::log(&format!("cannot change the tray tooltip: {error}"));
    }
}

/// Shows the application: its window, the browser (in browser mode), or the
/// setup window while the application is not open yet.
fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }

    let browser = app.try_state::<AppState>().map(|state| state.browser).unwrap_or(false);
    let chosen = config_of(app).map(|(_, config)| config.mode_chosen).unwrap_or(false);

    if chosen && browser {
        if let Some(url) = current_url(app) {
            util::open_browser(&url);
            return;
        }
    }

    open_setup_window(app);
}

/// Opens (or shows) the setup window.
fn open_setup_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return;
    }

    util::log("the setup window is opening");

    let _ = WebviewWindowBuilder::new(app, "setup", WebviewUrl::App("setup.html".into()))
        .title("InfoShop POS - setup")
        .inner_size(640.0, 840.0)
        .min_inner_size(560.0, 600.0)
        .resizable(true)
        .center()
        .build();
}

fn current_url(app: &AppHandle) -> Option<String> {
    app.try_state::<AppState>()
        .and_then(|state| state.url.lock().ok().and_then(|url| url.clone()))
}

fn stop_servers(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        util::log("stopping InfoShop safely");

        // The heartbeats stop before the database goes away, so no new sync
        // or backup starts while the servers are closing.
        if let Ok(mut guard) = state.sync.lock() {
            if let Some(mut sync) = guard.take() {
                util::log("stopping the sync heartbeat");
                sync.stop();
            }
        }

        if let Ok(mut guard) = state.backup.lock() {
            if let Some(mut backup) = guard.take() {
                util::log("stopping the backup heartbeat");
                backup.stop();
            }
        }

        if let Ok(mut guard) = state.servers.lock() {
            if let Some(mut servers) = guard.take() {
                servers.stop();
            }
        }

        util::log("InfoShop stopped safely");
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

    let mut config = PosConfig::load(&layout.pos_config_path());
    config.resolve_storage(layout.default_storage());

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

// ---------------------------------------------------------------- the setup

/// The layout of this installation.
pub(crate) fn layout(app: &AppHandle) -> Result<Layout, String> {
    app.try_state::<AppState>()
        .and_then(|state| state.layout.lock().ok().and_then(|layout| layout.clone()))
        .ok_or("The launcher is not ready yet.".to_string())
}

/// The configuration of this installation, with the storage of its bundle.
///
/// The bundle decides where the data lives, so a configuration written by an
/// older launcher - or by hand - cannot talk the installation out of it.
pub(crate) fn config_of(app: &AppHandle) -> Result<(PathBuf, PosConfig), String> {
    let layout = layout(app)?;
    let path = layout.pos_config_path();
    let mut config = PosConfig::load(&path);

    config.resolve_storage(layout.default_storage());
    config.sync_tls_setting();

    Ok((path, config))
}

/// The port the application serves on right now.
pub(crate) fn serving_port(app: &AppHandle) -> Option<u16> {
    app.try_state::<AppState>()
        .and_then(|state| state.http_port.lock().ok().and_then(|port| *port))
}

fn state_of(config: &PosConfig, serving: u16, mariadb_available: bool) -> SetupState {
    // The port counters use to reach this machine. A master that has already
    // chosen its role keeps the port it was saved with - that answers right
    // after a role switch too, before the restart the switch asks for.
    let shop_port = match (config.mode, config.mode_chosen) {
        (PosMode::Master, true) => config.http_port.unwrap_or(serving),
        _ => serving,
    };

    SetupState {
        chosen: config.mode_chosen,
        mode: config.mode.as_str().to_string(),
        master_url: config.master_url.clone().unwrap_or_default(),
        counter_name: config.counter_name.clone().unwrap_or_default(),
        client_id: config.client_id.clone().unwrap_or_default(),
        register_no: config.register_no,
        store_id: config.store_id,
        shop_url: util::lan_address(shop_port),
        timezone: config.timezone.clone(),
        db_storage: config.db_storage.as_str().to_string(),
        mariadb_available,
        port: serving,
        verify_tls: config.verify_tls,
        ready: config.is_ready(),
        app_version: String::new(),
        launcher_version: update::installed_launcher_version(),
    }
}

fn with_versions(mut state: SetupState, layout: &Layout) -> SetupState {
    state.app_version = update::installed_app_version(layout);
    state.launcher_version = update::installed_launcher_version();
    state
}

/// Saves the database of a fresh installation during its first setup.
#[tauri::command]
fn save_storage(app: AppHandle, storage: String) -> Result<SetupState, String> {
    let app_layout = layout(&app)?;
    let (path, mut config) = config_of(&app)?;

    let storage = match storage.trim().to_ascii_lowercase().as_str() {
        "sqlite" => pos::DbStorage::Sqlite,
        "mysql" | "mariadb" => pos::DbStorage::Mysql,
        other => {
            return Err(format!(
                "\"{other}\" is not a database. Choose SQLite or MariaDB."
            ))
        }
    };

    pos::choose_storage(&mut config, storage, app_layout.mariadb_available())?;
    pos::save_storage_choice(&path, storage)?;

    util::log(&format!(
        "the first setup chose {} for the database",
        storage.as_str()
    ));

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Does PHP's own list of timezones know this name?
///
/// `pos::is_valid_timezone` checks the shape of the name; this catches a zone
/// that looks right but does not exist (`Asia/Columbo`). If PHP cannot be
/// asked, the shape check stands.
fn known_timezone(layout: &Layout, timezone: &str) -> bool {
    use std::process::{Command, Stdio};

    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = Command::new(&layout.php_exe);
    command
        .args([
            "-r",
            "exit(in_array(getenv('INFOSHOP_TIMEZONE'), DateTimeZone::listIdentifiers(), true) ? 0 : 1);",
        ])
        .env("INFOSHOP_TIMEZONE", timezone)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    match command.status() {
        Ok(status) => status.success(),
        Err(_) => true,
    }
}

/// Saves the timezone of the shop and writes it into the application's `.env`.
#[tauri::command]
fn save_timezone(app: AppHandle, timezone: String) -> Result<SetupState, String> {
    let (path, mut config) = config_of(&app)?;
    let timezone = timezone.trim().to_string();

    if !pos::is_valid_timezone(&timezone) {
        return Err(format!(
            "\"{timezone}\" is not a timezone name. Use an IANA name such as Asia/Colombo (or UTC)."
        ));
    }

    let app_layout = layout(&app)?;

    if !known_timezone(&app_layout, &timezone) {
        return Err(format!(
            "\"{timezone}\" is not a timezone PHP knows. Use an IANA name such as Asia/Colombo (or UTC)."
        ));
    }

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    if config.timezone != timezone {
        config.timezone = timezone.clone();
        config.save(&path)?;
        util::log(&format!("the timezone of the shop is now {timezone}"));
    }

    crate::envfile::sync_env(&app_layout, &config, port)?;

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// The setup window asks this when it opens.
#[tauri::command]
fn setup_state(app: AppHandle) -> Result<SetupState, String> {
    let app_layout = layout(&app)?;
    let (_, config) = config_of(&app)?;
    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Makes this installation the master and saves it.
#[tauri::command]
fn finish_master(app: AppHandle) -> Result<SetupState, String> {
    let (path, mut config) = config_of(&app)?;
    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    config.become_master(port);
    config.save(&path)?;

    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, port)?;
    boot::clear_fresh_counter(&app_layout);

    util::log("the setup: this installation is the master");
    refresh_tray(&app);

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Changes the role of this computer.
///
/// The switch is destructive for the shop, so it needs an explicit
/// confirmation when the role actually changes.
pub(crate) fn change_role(config: &mut PosConfig, mode: PosMode, confirm: bool, port: u16) -> Result<(), String> {
    if config.mode_chosen && config.mode == mode {
        return Ok(());
    }

    if !confirm {
        return Err(
            "Turning this computer into another role changes what the whole shop expects of it. Confirm the change first."
                .to_string(),
        );
    }

    match mode {
        PosMode::Master => config.become_master(port),
        PosMode::Client => {
            // A master has no counter fields to keep; a counter that was a
            // counter keeps the ones it has.
            config.mode = PosMode::Client;
            config.mode_chosen = true;
        }
    }

    Ok(())
}

/// Switches this installation between master and counter.
#[tauri::command]
fn switch_role(app: AppHandle, mode: String, confirm: Option<bool>) -> Result<SetupState, String> {
    let (path, mut config) = config_of(&app)?;
    let mode = PosMode::parse(&mode);
    let serving = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    let port = match mode {
        PosMode::Master => config.http_port.unwrap_or(pos::MASTER_HTTP_PORT),
        PosMode::Client => serving,
    };

    change_role(&mut config, mode, confirm.unwrap_or(false), port)?;
    config.save(&path)?;

    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, serving)?;

    if config.mode == PosMode::Master {
        boot::clear_fresh_counter(&app_layout);
    }

    util::log(&format!("this installation is now a {}", mode.as_str()));
    refresh_tray(&app);

    Ok(with_versions(state_of(&config, serving, app_layout.mariadb_available()), &app_layout))
}

/// The current state of this counter.
#[tauri::command]
fn counter_status(app: AppHandle) -> Result<CounterStatus, String> {
    let (_, config) = config_of(&app)?;

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

    Ok(status_of(&config, port))
}

fn status_of(config: &PosConfig, port: u16) -> CounterStatus {
    CounterStatus {
        mode: config.mode.as_str().to_string(),
        master_url: config.master_url.clone().unwrap_or_default(),
        client_id: config.client_id.clone().unwrap_or_default(),
        token: config.client_token.clone().unwrap_or_default(),
        register_no: config.register_no,
        store_id: config.store_id,
        counter_name: config.counter_name.clone().unwrap_or_default(),
        ready: config.is_ready(),
        lan_address: util::lan_address(port),
        timezone: config.timezone.clone(),
        port,
        verify_tls: config.verify_tls,
    }
}

/// The counters of the master, so one of them can be picked.
#[tauri::command]
async fn list_counters(
    master_url: String,
    email: String,
    password: String,
    allow_untrusted: Option<bool>,
) -> Result<Vec<registration::MasterCounter>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::http::set_insecure_tls(allow_untrusted.unwrap_or(false));

        registration::list_counters(&master_url, &email, &password)
    })
    .await
    .map_err(|e| format!("The setup failed: {e}"))?
}

/// Takes the connection from a setup code the master handed out.
#[tauri::command]
async fn apply_setup_code(
    app: AppHandle,
    code: String,
    allow_untrusted: Option<bool>,
) -> Result<SetupState, String> {
    let (path, config) = config_of(&app)?;
    let fresh_counter = !config.mode_chosen;
    let parsed = setupcode::parse(&code)?;
    let insecure = allow_untrusted.unwrap_or(false);

    let config = tauri::async_runtime::spawn_blocking(move || {
        let mut config = config;
        pos::apply_code(&mut config, &parsed, insecure)?;
        config.save(&path)?;
        Ok::<PosConfig, String>(config)
    })
    .await
    .map_err(|e| format!("The setup failed: {e}"))??;

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));
    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, port)?;

    if fresh_counter && config.mode == PosMode::Client {
        boot::mark_fresh_counter(&app_layout)?;
        util::log("fresh counter: its demo books will be cleared on the next start");
    }

    util::log(&format!(
        "counter set up from a setup code: {} at {}",
        config.counter_name.clone().unwrap_or_default(),
        config.master_url.clone().unwrap_or_default()
    ));
    refresh_tray(&app);

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Points this counter at another address of its master.
///
/// The counter's own token is tried against the new address; only a master
/// that accepts it is saved, so the counter keeps its id and invoice series.
#[tauri::command]
async fn save_connection(
    app: AppHandle,
    master_url: String,
    allow_untrusted: Option<bool>,
) -> Result<SetupState, String> {
    let (path, config) = config_of(&app)?;
    let insecure = allow_untrusted.unwrap_or(false);

    let config = tauri::async_runtime::spawn_blocking(move || {
        let mut config = config;
        pos::keep_counter_at(&mut config, &master_url, insecure)?;
        config.save(&path)?;
        Ok::<PosConfig, String>(config)
    })
    .await
    .map_err(|e| format!("The setup failed: {e}"))??;

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));
    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, port)?;

    util::log(&format!(
        "this counter now points at {}",
        config.master_url.clone().unwrap_or_default()
    ));
    refresh_tray(&app);

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Registers this counter with a master.
#[tauri::command]
async fn register_counter(
    app: AppHandle,
    master_url: String,
    counter_name: String,
    email: String,
    password: String,
    client_id: Option<String>,
    new_counter: Option<bool>,
    allow_untrusted: Option<bool>,
) -> Result<SetupState, String> {
    let (path, mut config) = config_of(&app)?;
    let fresh_counter = !config.mode_chosen;
    let insecure = allow_untrusted.unwrap_or(false);

    let counter_name = counter_name.trim().to_string();

    // Only an explicit "create a new counter" allocates a fresh register.
    // Otherwise the picked counter - or the one this installation already is -
    // keeps its invoice series.
    let new_counter = new_counter.unwrap_or(false);
    let picked = client_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let keep = if new_counter {
        None
    } else {
        picked.or_else(|| config.client_id.clone())
    };

    let config = tauri::async_runtime::spawn_blocking(move || {
        crate::http::set_insecure_tls(insecure);

        let claim = match keep.as_deref() {
            Some(id) => Claim::Keep(id),
            None => Claim::New,
        };

        let registered = registration::register(
            &master_url,
            &counter_name,
            &email,
            &password,
            claim,
        )?;

        registration::apply(&mut config, &master_url, &registered, &counter_name);

        // The choice about the certificate of the master is remembered, so the
        // sync keeps talking to it after a restart.
        config.verify_tls = !insecure;
        config.sync_tls_setting();
        config.save(&path)?;

        util::log(&format!(
            "counter registered at {master_url} as {} in {}",
            registered.client_id, registered.store_name
        ));

        Ok::<PosConfig, String>(config)
    })
    .await
    .map_err(|e| format!("The setup failed: {e}"))??;

    refresh_tray(&app);

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));
    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, port)?;

    if fresh_counter && config.mode == PosMode::Client {
        boot::mark_fresh_counter(&app_layout)?;
        util::log("fresh counter: its demo books will be cleared on the next start");
    }

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Forgets the master: this installation becomes a master again.
#[tauri::command]
fn forget_master(app: AppHandle) -> Result<SetupState, String> {
    let (path, mut config) = config_of(&app)?;

    config.reset();
    config.mode_chosen = true;
    config.save(&path)?;

    let port = serving_port(&app).unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));
    let app_layout = layout(&app)?;
    crate::envfile::sync_env(&app_layout, &config, port)?;
    boot::clear_fresh_counter(&app_layout);

    util::log("the master was forgotten - this installation is a master again");
    refresh_tray(&app);

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
}

/// Starts the launcher again, so a new configuration takes effect.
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

/// Opens the setup window, so the values can be corrected.
#[tauri::command]
fn open_counter_setup(app: AppHandle) -> Result<(), String> {
    open_setup_window(&app);
    Ok(())
}

/// Checks the GitHub release manifest for a newer launcher bundle.
#[tauri::command]
async fn check_launcher_update(app: AppHandle) -> Result<update::LauncherUpdateInfo, String> {
    let app_layout = layout(&app)?;

    tauri::async_runtime::spawn_blocking(move || update::check_launcher_update(&app_layout))
        .await
        .map_err(|e| format!("The update check failed: {e}"))?
}

/// Downloads the launcher bundle, stages the update and restarts InfoShop.
///
/// The file swap is done by a small helper script after this process exits,
/// because a running `infoshop-pos.exe` cannot overwrite itself on Windows.
#[tauri::command]
async fn install_launcher_update(app: AppHandle) -> Result<String, String> {
    let app_layout = layout(&app)?;

    let prepared = tauri::async_runtime::spawn_blocking(move || {
        update::prepare_launcher_update(&app_layout)
    })
    .await
    .map_err(|e| format!("The update failed: {e}"))??;

    update::spawn_helper(&prepared)?;

    util::log(&format!(
        "launcher update {} prepared (app files updated: {}); restarting",
        prepared.version, prepared.app_updated
    ));

    stop_servers(&app);
    crate::release_single_instance();
    app.exit(0);

    Ok(format!(
        "Launcher {} is being installed. InfoShop will restart automatically.",
        prepared.version
    ))
}

/// Asks the master whether a counter can talk to it.
///
/// With `master_url` the typed address is tested, before it is saved; without
/// it the saved configuration is tested.
#[tauri::command]
async fn test_connection(
    app: AppHandle,
    master_url: Option<String>,
    allow_untrusted: Option<bool>,
) -> Result<pos::ConnectionReport, String> {
    let (_, config) = config_of(&app)?;

    // A checkbox that has not been saved yet is honoured here, so the test
    // answers for the master as the user is about to connect to it.
    let insecure = match allow_untrusted {
        Some(allow) => {
            crate::http::set_insecure_tls(allow);
            allow
        }
        None => {
            config.sync_tls_setting();
            !config.verify_tls
        }
    };

    let typed = master_url
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty());

    tauri::async_runtime::spawn_blocking(move || match typed {
        Some(url) => pos::test_master(
            &url,
            config.client_token.as_deref(),
            config.client_id.as_deref(),
            insecure,
        ),
        None => {
            if config.mode == PosMode::Master && config.master_url.is_none() {
                pos::ConnectionReport {
                    ok: false,
                    message: "Give the address of the master first.".to_string(),
                }
            } else {
                pos::test_connection(&config)
            }
        }
    })
    .await
    .map_err(|e| format!("The test failed: {e}"))
}

/// Runs one sync round now.
#[tauri::command]
async fn sync_now(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || sync_round(&app, true))
        .await
        .map_err(|e| format!("The sync failed: {e}"))
}

/// Runs a fresh resync of a counter now.
///
/// The setup window asks first: the command sends the waiting local work,
/// backs up the local database and downloads every master table again.
#[tauri::command]
async fn fresh_resync(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_layout = layout(&app)?;
        let (_, config) = config_of(&app)?;

        let db_port = app
            .try_state::<AppState>()
            .and_then(|state| state.db_port.lock().ok().and_then(|port| *port))
            .unwrap_or(0);

        let http_port = serving_port(&app)
            .unwrap_or(config.http_port.unwrap_or(pos::MASTER_HTTP_PORT));

        boot::run_resync(&app_layout, db_port, http_port, &config)
    })
    .await
    .map_err(|e| format!("The fresh resync failed: {e}"))?
}

/// Forgets the setup and returns this installation to the first-run screen.
///
/// The role, the master connection and the database choice are cleared, so
/// the database is not locked to the one picked the first time. The data
/// files stay unless `erase_data` asks for the current database to be erased.
/// The setup window confirms first and restarts the launcher afterwards.
#[tauri::command]
fn reset_installation(
    app: AppHandle,
    confirm: Option<bool>,
    erase_data: Option<bool>,
) -> Result<SetupState, String> {
    if !confirm.unwrap_or(false) {
        return Err("Resetting the installation needs a confirmation.".into());
    }

    let app_layout = layout(&app)?;
    let (path, mut config) = config_of(&app)?;
    let erase = erase_data.unwrap_or(false);

    if path.exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let backup = path.with_file_name(format!("pos.conf.reset-{stamp}.bak"));

        std::fs::copy(&path, &backup)
            .map_err(|e| format!("the old setup could not be backed up: {e}"))?;

        util::log(&format!(
            "the setup was reset; the old configuration was saved as {}",
            backup.display()
        ));
    }

    // Stop the heartbeats and the servers, and forget the URL they served.
    stop_servers(&app);

    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut url) = state.url.lock() {
            *url = None;
        }
        if let Ok(mut port) = state.db_port.lock() {
            *port = None;
        }
        if let Ok(mut port) = state.http_port.lock() {
            *port = None;
        }
    }

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }

    boot::clear_fresh_counter(&app_layout);

    if erase {
        match config.db_storage {
            pos::DbStorage::Sqlite => {
                bootstrap::remove_sqlite_files(&app_layout);
                util::log("the SQLite database was erased for the reset");
            }
            pos::DbStorage::Mysql => {
                let _ = std::fs::remove_dir_all(&app_layout.datadir);
                util::log("the MariaDB data directory was erased for the reset");
            }
        }
    }

    config.reset_installation();
    config.db_storage = app_layout.default_storage();
    config.save_first_run(&path)?;

    refresh_tray(&app);

    let port = serving_port(&app).unwrap_or(pos::MASTER_HTTP_PORT);

    Ok(with_versions(state_of(&config, port, app_layout.mariadb_available()), &app_layout))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setupcode::SetupCode;

    fn counter_config() -> PosConfig {
        let mut config = PosConfig::default();
        config.become_master(8080);
        config.apply_setup_code(&SetupCode {
            master_url: "http://192.168.1.10:8080".to_string(),
            client_id: "abc-123".to_string(),
            token: "1|secret".to_string(),
            register_no: Some(2),
            store_id: Some(1),
            counter_name: Some("Counter 1".to_string()),
        });
        config
    }

    #[test]
    fn switching_the_role_needs_a_confirmation() {
        let mut config = PosConfig::default();
        config.become_master(8080);

        let error = change_role(&mut config, PosMode::Client, false, 8080)
            .expect_err("the switch must be confirmed");

        assert!(error.contains("Confirm"), "the error says: {error}");
        assert_eq!(config.mode, PosMode::Master);
        assert!(config.mode_chosen);
    }

    #[test]
    fn a_counter_turned_master_clears_its_counter_fields() {
        let mut config = counter_config();

        change_role(&mut config, PosMode::Master, true, 8080).expect("the change is confirmed");

        assert_eq!(config.mode, PosMode::Master);
        assert!(config.mode_chosen);
        assert_eq!(config.http_port, Some(8080));
        assert!(config.master_url.is_none());
        assert!(config.client_token.is_none());
        assert!(config.client_id.is_none());
        assert!(config.register_no.is_none());
        assert!(config.store_id.is_none());
        assert!(config.counter_name.is_none());
    }

    #[test]
    fn a_master_turned_counter_starts_without_a_master() {
        let mut config = PosConfig::default();
        config.become_master(8080);

        change_role(&mut config, PosMode::Client, true, 8080).expect("the change is confirmed");

        assert_eq!(config.mode, PosMode::Client);
        assert!(config.mode_chosen);
        assert!(config.master_url.is_none());
        assert!(config.client_token.is_none());
        assert!(!config.is_ready());
    }

    #[test]
    fn the_same_role_changes_nothing_without_a_confirmation() {
        let mut config = counter_config();

        change_role(&mut config, PosMode::Client, false, 8080).expect("nothing changes");

        assert_eq!(config.mode, PosMode::Client);
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
    }

    #[test]
    fn a_master_has_no_sync_item_in_the_tray() {
        let mut config = PosConfig::default();
        config.become_master(8080);

        let ids: Vec<&str> = tray_entries(&config).into_iter().map(|(id, _)| id).collect();

        assert!(!ids.contains(&"sync"), "the items are: {ids:?}");
        assert!(ids.contains(&"setup"));
        assert!(ids.contains(&"quit"));
    }

    #[test]
    fn a_counter_has_a_sync_item_in_the_tray() {
        let config = counter_config();

        let ids: Vec<&str> = tray_entries(&config).into_iter().map(|(id, _)| id).collect();

        assert!(ids.contains(&"sync"), "the items are: {ids:?}");
    }

    #[test]
    fn the_tray_tooltip_names_the_role() {
        let mut unconfigured = PosConfig::default();
        unconfigured.mode_chosen = false;
        assert_eq!(tray_tooltip(&unconfigured), "InfoShop POS - setup needed");

        let mut master = PosConfig::default();
        master.become_master(8080);
        assert_eq!(tray_tooltip(&master), "InfoShop POS - the shop's server");

        let counter = counter_config();
        assert_eq!(
            tray_tooltip(&counter),
            "InfoShop POS - Counter 1 of http://192.168.1.10:8080"
        );
    }

    #[test]
    fn a_counter_without_a_master_says_so_in_the_tray() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.mode_chosen = true;

        assert_eq!(tray_tooltip(&config), "InfoShop POS - Counter, not connected yet");
    }

    #[test]
    fn the_setup_state_reports_the_master_address_the_counters_use() {
        let mut config = PosConfig::default();
        config.become_master(8080);

        let state = state_of(&config, 8080, true);

        assert_eq!(state.mode, "master");
        assert!(state.chosen);
        assert_eq!(state.port, 8080);
        assert!(state.shop_url.ends_with(":8080"), "the address is: {}", state.shop_url);
        assert_eq!(state.db_storage, "sqlite");
        assert!(state.mariadb_available);
    }

    #[test]
    fn the_setup_state_and_counter_status_report_the_timezone_of_the_shop() {
        let mut config = PosConfig::default();
        config.become_master(8080);
        config.timezone = "Asia/Colombo".to_string();

        let state = state_of(&config, 8080, false);
        assert_eq!(state.timezone, "Asia/Colombo");
        assert!(!state.mariadb_available);

        let status = status_of(&config, 8080);
        assert_eq!(status.timezone, "Asia/Colombo");
    }
}
