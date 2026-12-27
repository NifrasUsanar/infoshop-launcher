//! The startup sequence shared by both front-ends (native window / browser).
//!
//! Resolves the bundle layout, prepares the runtime files, starts MariaDB and
//! PHP and returns the running servers plus the URL of the application.

use crate::layout::Layout;
use crate::pos::{DbStorage, PosConfig, PosMode, MASTER_HTTP_PORT};
use crate::servers::Servers;
use crate::util;
use crate::{bootstrap, envfile, pos, storage};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Boot {
    #[allow(dead_code)]
    pub layout: Layout,
    pub servers: Servers,
    pub url: String,
    /// The port the database listens on.
    pub db_port: u16,
    /// The port the application serves on.
    pub http_port: u16,
    /// The till configuration this installation runs with.
    #[allow(dead_code)]
    pub pos: PosConfig,
    /// The heartbeat that keeps a till in step with its master.
    pub sync: Option<SyncThread>,
}

pub fn start(root: Option<std::path::PathBuf>) -> Result<Boot, String> {
    let layout = Layout::resolve(root)?;

    std::fs::create_dir_all(&layout.logs_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.logs_dir.display()))?;
    util::init_log(&layout.logs_dir.join("launcher.log"));
    util::log("launcher starting");

    // The till configuration: master or client, and the master it talks to.
    let mut pos = pos::PosConfig::load(&layout.pos_config_path());
    util::log(&format!(
        "till mode: {} ({}) - timezone {} - storage {}",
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

    let db_port = util::free_port()?;

    // A master must be reachable from the other machines of the shop, so it
    // serves on a known port and listens on every interface. A till talks to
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

    // The port the master serves on is worth keeping: the tills have to be
    // told where to find it.
    if pos.mode == PosMode::Master && pos.mode_chosen && pos.http_port != Some(http_port) {
        pos.http_port = Some(http_port);
        if let Err(message) = pos.save(&layout.pos_config_path()) {
            util::log(&format!("WARNING: cannot keep the port of the master: {message}"));
        }
    }

    // Never serve a Vite dev-server pointer; the bundle ships built assets.
    bootstrap::ensure_built_assets(&layout);

    if layout.dev_mode && pos.db_storage == DbStorage::Mysql {
        bootstrap::init_datadir(&layout)?;
    }

    let servers = Servers::start(&layout, db_port, http_port, &bind_address, &pos)?;

    if layout.dev_mode {
        bootstrap::ensure_database(&layout, db_port, http_port, &pos)?;
    }

    // A till keeps itself in step with its master on its own; the master has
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

    let url = format!("http://127.0.0.1:{http_port}");
    Ok(Boot {
        layout,
        servers,
        url,
        db_port,
        http_port,
        pos,
        sync,
    })
}

/// The heartbeat that keeps a till in step with its master.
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
            // The first round right away: a till that was just set up needs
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
        return "This till is not registered with a master yet.".to_string();
    }

    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg("artisan")
        .arg("pos:sync")
        .current_dir(&layout.app_dir)
        .stdin(Stdio::null());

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
