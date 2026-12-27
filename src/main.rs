#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! InfoShop POS launcher.
//!
//! Starts the bundled MariaDB + PHP servers and shows the Laravel app:
//!   * by default in its own native window (Tauri),
//!   * with `--browser` in the user's default browser.
//!
//! The launcher also owns the till configuration: whether this installation
//! is the shop's master or a client, and which master a client talks to.
//! It lives in `data/pos.conf` and is handed to the application through the
//! generated `.env` and the environment of the PHP process.
//!
//! Usage: `infoshop-pos.exe [--root <bundle-folder>] [--browser] [--no-browser]
//!         [--master | --client] [--master-url <url>] [--setup] [--reset-till]
//!         [--timezone <name>] [--register --till-name <name>]`

mod boot;
mod bootstrap;
mod envfile;
mod http;
mod layout;
mod pos;
mod registration;
mod servers;
mod storage;
mod tray;
mod util;
mod window;
mod wizard;

use crate::pos::PosMode;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

/// How the application is presented to the user.
enum Mode {
    /// Native window (Tauri).
    Window,
    /// Default browser; `open` controls whether the browser is launched.
    Browser { open: bool },
}

/// What the command line asked for.
struct Options {
    root: Option<PathBuf>,
    mode: Mode,
    /// Switch this installation to master or client.
    set_mode: Option<PosMode>,
    /// The address of the master a client talks to.
    master_url: Option<String>,
    /// Open the till setup window.
    setup: bool,
    /// Register this till with a master, without a window.
    register: bool,
    /// The name this till carries on the master.
    till_name: Option<String>,
    /// Forget the master and become a master again.
    reset_till: bool,
    /// The timezone of the shop (`Asia/Colombo`, `UTC`, ...).
    timezone: Option<String>,
    help: bool,
}

/// The single-instance lock, kept so a restart can hand it over.
static MUTEX_HANDLE: AtomicIsize = AtomicIsize::new(0);

fn main() {
    let options = parse_args();

    if options.help {
        print_help();
        return;
    }

    // The flags that change the till configuration do nothing else: they
    // change it and stop. The application is started separately.
    if options.changes_till() {
        if let Err(message) = apply_options(&options) {
            fatal(&message);
        }

        match describe_till(&options) {
            Ok(message) => finish_headless(&message),
            Err(message) => fatal(&message),
        }

        return;
    }

    // A till may also register itself without a window, for scripted installs.
    if options.register {
        match register_till(&options) {
            Ok(message) => {
                finish_headless(&message);
                return;
            }
            Err(message) => fatal(&message),
        }
    }

    if let Err(message) = run(options) {
        fatal(&message);
    }
}

impl Options {
    /// Do the flags ask for a change of the till configuration?
    fn changes_till(&self) -> bool {
        self.set_mode.is_some()
            || self.master_url.is_some()
            || self.reset_till
            || self.timezone.is_some()
    }
}

/// Describes the till configuration after the change.
fn describe_till(options: &Options) -> Result<String, String> {
    let layout = layout::Layout::resolve(options.root.clone())?;
    let _ = std::fs::create_dir_all(&layout.logs_dir);
    util::init_log(&layout.logs_dir.join("launcher.log"));

    let config = pos::PosConfig::load(&layout.pos_config_path());

    let message = match config.mode {
        pos::PosMode::Master => format!(
            "This installation is a master: it serves the shop's own data. Timezone: {}.",
            config.timezone
        ),
        pos::PosMode::Client => format!(
            "This installation is a till of {}. It keeps its client id {} and invoices under register {}. Timezone: {}.",
            config.master_url.clone().unwrap_or_else(|| "-".to_string()),
            config.client_id.clone().unwrap_or_else(|| "-".to_string()),
            config.register_no.map(|no| no.to_string()).unwrap_or_else(|| "-".to_string()),
            config.timezone,
        ),
    };

    Ok(message)
}

/// Registers this installation as a till of a master, without a window.
///
/// The credentials come from the environment (`INFOSHOP_TILL_EMAIL` and
/// `INFOSHOP_TILL_PASSWORD`) so that they never appear in the list of
/// running programs.
fn register_till(options: &Options) -> Result<String, String> {
    let layout = layout::Layout::resolve(options.root.clone())?;
    let _ = std::fs::create_dir_all(&layout.logs_dir);
    util::init_log(&layout.logs_dir.join("launcher.log"));

    let path = layout.pos_config_path();
    let mut config = pos::PosConfig::load(&path);

    let master_url = options
        .master_url
        .clone()
        .or_else(|| config.master_url.clone())
        .ok_or_else(|| "Give the address of the master with --master-url.".to_string())?;

    let email = std::env::var("INFOSHOP_TILL_EMAIL")
        .map_err(|_| "Set INFOSHOP_TILL_EMAIL to the mail address of the shop's administrator.".to_string())?;

    let password = std::env::var("INFOSHOP_TILL_PASSWORD")
        .map_err(|_| "Set INFOSHOP_TILL_PASSWORD to that administrator's password.".to_string())?;

    let till_name = options
        .till_name
        .clone()
        .or_else(|| config.till_name.clone())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_else(|| "Till".to_string());

    let registered = registration::register(
        &master_url,
        &till_name,
        &email,
        &password,
        config.client_id.as_deref(),
    )
    .map_err(|e| format!("The till could not be registered: {e}"))?;

    registration::apply(&mut config, &master_url, &registered, &till_name);
    config
        .save(&path)
        .map_err(|e| format!("The till configuration could not be written: {e}"))?;

    Ok(format!(
        "till \"{}\" registered at {master_url} as {} (register {})",
        till_name, registered.client_id, registered.register_no
    ))
}

fn parse_args() -> Options {
    let mut options = Options {
        root: None,
        mode: Mode::Window,
        set_mode: None,
        master_url: None,
        setup: false,
        register: false,
        till_name: None,
        reset_till: false,
        timezone: None,
        help: false,
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => options.root = args.next().map(PathBuf::from),
            "--browser" => options.mode = Mode::Browser { open: true },
            "--no-browser" => options.mode = Mode::Browser { open: false },
            "--master" => options.set_mode = Some(PosMode::Master),
            "--client" => options.set_mode = Some(PosMode::Client),
            "--master-url" => options.master_url = args.next(),
            "--till-name" => options.till_name = args.next(),
            "--setup" | "--register-window" => options.setup = true,
            "--register" => options.register = true,
            "--reset-till" => options.reset_till = true,
            "--timezone" => options.timezone = args.next(),
            "--help" | "-h" | "/?" => options.help = true,
            _ => {}
        }
    }

    options
}

/// Applies the till flags to the saved configuration.
fn apply_options(options: &Options) -> Result<(), String> {
    if options.set_mode.is_none()
        && options.master_url.is_none()
        && !options.reset_till
        && options.timezone.is_none()
    {
        return Ok(());
    }

    let layout = layout::Layout::resolve(options.root.clone())?;
    let path = layout.pos_config_path();
    let mut config = pos::PosConfig::load(&path);

    if options.reset_till {
        config.reset();
        util::log("the till was reset - this installation is a master again");
    }

    if let Some(timezone) = &options.timezone {
        let timezone = timezone.trim();

        if !pos::is_valid_timezone(timezone) {
            return Err(format!(
                "\"{timezone}\" is not a timezone name. Use an IANA name such as Asia/Colombo (or UTC)."
            ));
        }

        config.timezone = timezone.to_string();
        util::log(&format!("the timezone of the shop is now {timezone}"));
    }

    if let Some(mode) = options.set_mode {
        config.mode = mode;
    }

    if let Some(url) = &options.master_url {
        let url = url.trim();

        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err("The address of the master must start with http:// or https://.".into());
        }

        config.master_url = Some(url.trim_end_matches('/').to_string());
    }

    config.save(&path)
}

fn run(options: Options) -> Result<(), String> {
    // Single instance: one launcher (and one database) per machine.
    if !acquire_single_instance() {
        util::log("another launcher instance is already running - exiting");
        if matches!(options.mode, Mode::Window) {
            fatal("InfoShop POS is already running.\n\nOpen it from the taskbar tray icon.");
        }
        return Ok(());
    }

    match options.mode {
        Mode::Window => window::run(options.root, options.setup),
        Mode::Browser { open } => {
            if options.setup {
                fatal(
                    "The till setup needs the application window.\n\n\
                     Start InfoShop POS without --browser and pick \"Till setup\" in the tray menu.",
                );
            }

            let mut started = boot::start(options.root)?;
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

    MUTEX_HANDLE.store(handle as isize, Ordering::SeqCst);

    // The handle is intentionally never closed while the launcher runs: it
    // must live as long as the process so the mutex stays owned. Raw Win32
    // handles have no Drop.
    unsafe { GetLastError() != ERROR_ALREADY_EXISTS }
}

/// Hands the single-instance lock back, so a new launcher can start.
pub fn release_single_instance() {
    use windows_sys::Win32::Foundation::CloseHandle;

    let handle = MUTEX_HANDLE.swap(0, Ordering::SeqCst);

    if handle != 0 {
        unsafe { CloseHandle(handle as *mut std::ffi::c_void) };
    }
}

/// Reports the result of a command that ran without a window.
///
/// The launcher has no console of its own, so the message is shown in a box
/// and written to the log.
fn finish_headless(message: &str) {
    util::log(message);

    let title = util::wide("InfoShop POS");
    let body = util::wide(message);

    #[cfg(debug_assertions)]
    {
        println!("{message}");
    }

    #[cfg(not(debug_assertions))]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            0x0000_0040, // MB_ICONINFORMATION
        );
    }

    let _ = (body, title);
}

fn print_help() {
    let text = "\
InfoShop POS launcher

  --root <folder>    run against another bundle folder
  --browser          show the application in the default browser
  --no-browser       start without opening the browser
  --master           run this installation as the master (the shop's server)
  --client           run this installation as a client (a till)
  --master-url <url> the master a client talks to (http:// or https://)
  --setup            open the till setup window
  --register         register this till with a master, without a window
  --till-name <name> the name this till carries on the master
  --reset-till       forget the master and become a master again
  --timezone <name>  the timezone of the shop (IANA name, e.g. Asia/Colombo)
  --help             show this text

  A headless registration takes its credentials from the environment:
    set INFOSHOP_TILL_EMAIL=admin@example.com
    set INFOSHOP_TILL_PASSWORD=...
    infoshop-pos.exe --register --master-url http://192.168.1.10:8080
";

    let title = util::wide("InfoShop POS");
    let body = util::wide(text);

    #[cfg(debug_assertions)]
    {
        println!("{text}");
    }

    #[cfg(not(debug_assertions))]
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW;
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            0x0000_0040, // MB_ICONINFORMATION
        );
    }

    let _ = (body, title);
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
