//! The startup sequence shared by both front-ends (native window / browser).
//!
//! Resolves the bundle layout, prepares the runtime files, starts MariaDB and
//! PHP and returns the running servers plus the URL of the application.

use crate::layout::Layout;
use crate::pos::{DbStorage, PosConfig, PosMode, MASTER_HTTP_PORT};
use crate::servers::Servers;
use crate::util;
use crate::{bootstrap, envfile, pos, storage};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// The launcher is a window, not a terminal. A console program it starts -
// the PHP interpreter - would otherwise open a console window of its own on
// the desktop, and the user would see a black box appear every time a sync
// round runs.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The marker left by a fresh counter setup. On the next boot the launcher
/// clears the demo books the portable bundle carries before the first sync.
const FRESH_COUNTER_MARKER: &str = "fresh-counter.pending";

pub struct Boot {
    #[allow(dead_code)]
    pub layout: Layout,
    pub servers: Servers,
    pub url: String,
    /// The port the database listens on.
    pub db_port: u16,
    /// The port the application serves on.
    pub http_port: u16,
    /// The counter configuration this installation runs with.
    #[allow(dead_code)]
    pub pos: PosConfig,
    /// The heartbeat that keeps a counter in step with its master.
    pub sync: Option<SyncThread>,
    /// The daily local backup check (both master and counter).
    pub backup: Option<BackupThread>,
}

/// Remembers that this installation has just been set up as a fresh counter,
/// so the demo books of the bundle are cleared at the next start.
pub fn mark_fresh_counter(layout: &Layout) -> Result<(), String> {
    std::fs::create_dir_all(&layout.data_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.data_dir.display()))?;

    std::fs::write(layout.data_dir.join(FRESH_COUNTER_MARKER), b"1")
        .map_err(|e| format!("cannot mark the fresh counter: {e}"))
}

/// Drops the marker when an installation is (or becomes) a master.
pub fn clear_fresh_counter(layout: &Layout) {
    let _ = std::fs::remove_file(layout.data_dir.join(FRESH_COUNTER_MARKER));
}

/// Runs the one-time cleanup of the bundle's demo books on a fresh counter.
fn prepare_fresh_counter(layout: &Layout, db_port: u16, http_port: u16, pos: &PosConfig) {
    let marker = layout.data_dir.join(FRESH_COUNTER_MARKER);

    if !marker.exists() {
        return;
    }

    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg("artisan")
        .arg("pos:prepare-counter")
        .arg("--force")
        .current_dir(&layout.app_dir)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    for (key, value) in envfile::runtime_env(layout, db_port, http_port, pos) {
        cmd.env(key, value);
    }

    match cmd.output() {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout).to_string();
            let summary = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .last()
                .unwrap_or("demo books cleared");

            util::log(&format!("fresh counter: {summary}"));
            let _ = std::fs::remove_file(&marker);
        }
        Ok(output) => {
            util::log(&format!(
                "WARNING: preparing the fresh counter failed: {} {}",
                String::from_utf8_lossy(&output.stdout).trim(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(error) => {
            util::log(&format!(
                "WARNING: could not start preparing the fresh counter: {error}"
            ));
        }
    }
}

pub fn start(root: Option<std::path::PathBuf>) -> Result<Boot, String> {
    let layout = Layout::resolve(root)?;

    std::fs::create_dir_all(&layout.logs_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.logs_dir.display()))?;
    util::init_log(&layout.logs_dir.join("launcher.log"));
    util::log("launcher starting");

    // The counter configuration: master or client, and the master it talks to.
    let mut pos = pos::PosConfig::load(&layout.pos_config_path());

    // The bundle decides where the data lives: a bundle that carries MariaDB
    // needs the server the launcher starts, a bundle without it keeps its
    // data in a SQLite file.
    pos.resolve_storage(layout.default_storage());

    if !layout.pos_config_path().exists() {
        util::log(
            "WARNING: no configuration yet - the setup has not been finished. \
             Starting with the defaults of this bundle.",
        );
    }

    util::log(&format!(
        "counter mode: {} ({}) - timezone {} - storage {}",
        pos.mode.as_str(),
        pos.master_url.clone().unwrap_or_else(|| "-".to_string()),
        pos.timezone,
        pos.db_storage.as_str()
    ));

    layout.validate(pos.db_storage)?;

    // public/storage -> storage/app/public (Laravel uploads). The bundle cannot
    // ship a junction, so make sure it exists before the app is served.
    if !layout.dev_mode {
        if let Err(message) = storage::ensure_public_storage_link(&layout.app_dir) {
            util::log(&format!("WARNING: cannot create public/storage link: {message}"));
        }
    }

    // Only a MariaDB installation needs a database port.
    let db_port = if pos.db_storage == pos::DbStorage::Mysql {
        util::free_port()?
    } else {
        0
    };

    // A master must be reachable from the other machines of the shop, so it
    // serves on a known port and listens on every interface. A counter talks to
    // its master and serves nobody, so it keeps a port of its own.
    let (http_port, bind_address) = match pos.mode {
        PosMode::Master => {
            let port = if util::port_free(MASTER_HTTP_PORT) {
                MASTER_HTTP_PORT
            } else {
                let other = util::free_port()?;
                util::log(&format!(
                    "port {MASTER_HTTP_PORT} is taken - the master serves on {other} instead"
                ));
                other
            };

            (port, "0.0.0.0".to_string())
        }
        PosMode::Client => (util::free_port()?, "127.0.0.1".to_string()),
    };

    // MariaDB only: a server left behind by an earlier run would keep the
    // data directory locked, and my.ini carries the port and the paths. A
    // SQLite installation has neither.
    if pos.db_storage == DbStorage::Mysql {
        crate::servers::stop_leftover_mysql(&layout);
        envfile::write_my_ini(&layout, db_port)?;
    }

    envfile::write_env(&layout, db_port, http_port, &pos)?;

    // The port the master serves on is worth keeping: the counters have to be
    // told where to find it.
    if pos.mode == PosMode::Master && pos.mode_chosen && pos.http_port != Some(http_port) {
        pos.http_port = Some(http_port);
        if let Err(message) = pos.save(&layout.pos_config_path()) {
            util::log(&format!("WARNING: cannot keep the port of the master: {message}"));
        }
    }

    // Never serve a Vite dev-server pointer; the bundle ships built assets.
    bootstrap::ensure_built_assets(&layout);

    // A MariaDB installation whose data directory is missing - a development
    // checkout or an installation that erased its database on reset - gets a
    // fresh data directory before the server starts and the app's database
    // after it does.
    let mut fresh_mariadb = false;

    if pos.db_storage == DbStorage::Sqlite {
        bootstrap::ensure_sqlite_database(&layout, db_port, http_port, &pos)?;
    } else if !layout.datadir.join("mysql").exists() {
        bootstrap::init_datadir(&layout)?;
        fresh_mariadb = true;
    }

    let servers = Servers::start(&layout, db_port, http_port, &bind_address, &pos)?;

    let pending_app_update = layout.data_dir.join("app-updated.pending").exists();

    if pos.db_storage == DbStorage::Mysql
        && (layout.dev_mode || fresh_mariadb || pending_app_update)
    {
        bootstrap::ensure_database(&layout, db_port, http_port, &pos)?;
    }

    if pending_app_update {
        // SQLite already ran the new migrations in ensure_sqlite_database()
        // before the servers started; MariaDB ran them above. Clear any cached
        // config/views/routes left by the previous app version either way.
        bootstrap::run_artisan(&layout, db_port, http_port, &pos, &["optimize:clear"])?;
        let _ = std::fs::remove_file(&layout.data_dir.join("app-updated.pending"));
        util::log("applied pending app update: migrations and cache clear completed");
    }

    // A fresh counter carries the bundle's demo books. Clear them once,
    // before the first round goes out, so its reports only know its own sales.
    if pos.mode == PosMode::Client {
        prepare_fresh_counter(&layout, db_port, http_port, &pos);
    } else {
        clear_fresh_counter(&layout);
    }

    // A counter keeps itself in step with its master on its own; the master has
    // nothing to sync with.
    let sync = match pos.mode {
        PosMode::Client => Some(SyncThread::start(
            layout.clone(),
            db_port,
            http_port,
            pos.sync_interval_minutes,
        )),
        PosMode::Master => None,
    };

    // Both roles keep their own books: one backup a day, taken locally by the
    // launcher without needing an external scheduler or a public URL.
    let backup = Some(BackupThread::start(layout.clone(), db_port, http_port));

    let url = format!("http://127.0.0.1:{http_port}");
    Ok(Boot {
        layout,
        servers,
        url,
        db_port,
        http_port,
        pos,
        sync,
        backup,
    })
}

/// The heartbeat that keeps a counter in step with its master.
///
/// It runs the application's own sync command on a fixed interval; the command
/// decides by itself whether the round is due, so a round that was missed
/// does not turn into a burst later.
pub struct SyncThread {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl SyncThread {
    fn start(
        layout: Layout,
        db_port: u16,
        http_port: u16,
        interval_minutes: u32,
    ) -> SyncThread {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            // The first round right away: a counter that was just set up needs
            // the master's data before it can sell anything.
            let pos = pos::PosConfig::load(&layout.pos_config_path());
            run_sync(&layout, db_port, http_port, &pos, false);

            loop {
                if !sleep_until_stopped(&flag, interval_minutes as u64 * 60) {
                    break;
                }

                // The configuration is read again every round, so a changed
                // interval takes effect without a restart.
                let pos = pos::PosConfig::load(&layout.pos_config_path());

                if pos.mode != PosMode::Client {
                    break;
                }

                run_sync(&layout, db_port, http_port, &pos, false);
            }

            util::log("the sync heartbeat stopped");
        });

        SyncThread {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SyncThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The launcher's local backup heartbeat.
///
/// It asks the application once an hour whether a backup is due. The command
/// looks at the newest backup ZIP, so a manual "Backup Now" counts too and a
/// missed day is caught up on the next start.
pub struct BackupThread {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BackupThread {
    fn start(layout: Layout, db_port: u16, http_port: u16) -> BackupThread {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);

        let handle = std::thread::spawn(move || {
            run_backup_if_due(&layout, db_port, http_port);

            loop {
                if !sleep_until_stopped(&flag, 3600) {
                    break;
                }

                run_backup_if_due(&layout, db_port, http_port);
            }

            util::log("the backup heartbeat stopped");
        });

        BackupThread {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);

        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BackupThread {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Runs `backup:run --if-due`, which decides from the newest backup whether
/// another one is needed.
pub fn run_backup_if_due(layout: &Layout, db_port: u16, http_port: u16) -> String {
    let pos = pos::PosConfig::load(&layout.pos_config_path());

    if !pos.mode_chosen {
        return "The setup is not finished - no backup yet.".to_string();
    }

    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg("artisan")
        .arg("backup:run")
        .arg("--if-due")
        .current_dir(&layout.app_dir)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    for (key, value) in envfile::runtime_env(layout, db_port, http_port, &pos) {
        cmd.env(key, value);
    }

    let output = match cmd.output() {
        Ok(output) => output,
        Err(error) => {
            let message = format!("the backup could not be started: {error}");
            util::log(&message);
            return message;
        }
    };

    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let errors = String::from_utf8_lossy(&output.stderr).to_string();

    let summary = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .last()
        .unwrap_or("The backup check finished.")
        .to_string();

    if output.status.success() {
        if summary != "The next backup is not due yet." {
            util::log(&format!("backup: {summary}"));
        }
    } else {
        util::log(&format!(
            "WARNING: backup failed: {} {}",
            text.trim().replace('\n', " | "),
            errors.trim().replace('\n', " | ")
        ));
    }

    if !errors.trim().is_empty() {
        util::log(&format!("backup errors: {}", errors.trim()));
    }

    summary
}

/// Waits, but gives up as soon as the launcher asks it to stop.
fn sleep_until_stopped(stop: &AtomicBool, seconds: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);

    while Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return false;
        }

        std::thread::sleep(Duration::from_millis(200));
    }

    !stop.load(Ordering::SeqCst)
}

/// Runs one round of the sync and returns what it did.
pub fn run_sync(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
    force: bool,
) -> String {
    if pos.mode != PosMode::Client {
        return "This installation is a master - there is nothing to sync with.".to_string();
    }

    if !pos.is_ready() {
        return "This counter is not registered with a master yet.".to_string();
    }

    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg("artisan")
        .arg("pos:sync")
        .current_dir(&layout.app_dir)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    if force {
        cmd.arg("--force");
    }

    for (key, value) in envfile::runtime_env(layout, db_port, http_port, pos) {
        cmd.env(key, value);
    }

    let output = match cmd.output() {
        Ok(output) => output,
        Err(error) => {
            let message = format!("the sync could not be started: {error}");
            util::log(&message);
            return message;
        }
    };

    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let errors = String::from_utf8_lossy(&output.stderr).to_string();

    util::log(&format!("sync round: {}", text.trim().replace('\n', " | ")));

    if !errors.trim().is_empty() {
        util::log(&format!("sync errors: {}", errors.trim()));
    }

    // The command says what it did; the last line of it is the summary.
    let summary = text
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .last()
        .unwrap_or("The sync round finished.")
        .to_string();

    summary
}

/// Runs a fresh resync of a counter and returns its summary line.
///
/// The setup window asks the user first; `--force` only skips the artisan
/// confirmation because the launcher already asked. The command sends the
/// waiting local work first and stops untouched when anything cannot be sent.
pub fn run_resync(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
) -> Result<String, String> {
    if pos.mode != PosMode::Client {
        return Err("This installation is a master - it has no master to resync with.".to_string());
    }

    if !pos.is_ready() {
        return Err("This counter is not registered with a master yet.".to_string());
    }

    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg("artisan")
        .arg("pos:resync")
        .arg("--force")
        .current_dir(&layout.app_dir)
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    for (key, value) in envfile::runtime_env(layout, db_port, http_port, pos) {
        cmd.env(key, value);
    }

    let output = match cmd.output() {
        Ok(output) => output,
        Err(error) => {
            let message = format!("the fresh resync could not be started: {error}");
            util::log(&message);
            return Err(message);
        }
    };

    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let errors = String::from_utf8_lossy(&output.stderr).to_string();

    util::log(&format!("fresh resync: {}", text.trim().replace('\n', " | ")));

    if !errors.trim().is_empty() {
        util::log(&format!("fresh resync errors: {}", errors.trim()));
    }

    if output.status.success() {
        let summary = text
            .lines()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
            .last()
            .unwrap_or("Fresh resync complete.")
            .to_string();

        return Ok(summary);
    }

    let last = text
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .last()
        .or_else(|| errors.lines().map(|line| line.trim()).find(|line| !line.is_empty()))
        .unwrap_or("The fresh resync failed.")
        .to_string();

    Err(last)
}
