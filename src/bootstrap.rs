//! Development-mode database bootstrap.
//!
//! A shipped bundle contains an already-migrated data directory, so none of
//! this runs for end users. When the launcher is started straight from
//! `target/release` (developer machine) the local `data/mysql` may not exist
//! yet; these helpers initialise it and migrate/seed the app automatically.

use crate::envfile;
use crate::layout::{Layout, DB_NAME, DB_ROOT_PASS};
use crate::pos::PosConfig;
use crate::util::log;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Creates the MariaDB system tables in `data/mysql` if they are missing.
pub fn init_datadir(layout: &Layout) -> Result<(), String> {
    if layout.datadir.join("mysql").exists() {
        return Ok(());
    }

    log("dev: initialising the MariaDB data directory");

    if layout.datadir.exists() {
        let _ = std::fs::remove_dir_all(&layout.datadir);
    }
    std::fs::create_dir_all(&layout.datadir)
        .map_err(|e| format!("cannot create {}: {e}", layout.datadir.display()))?;

    let installer = layout.mariadb_bin.join("mariadb-install-db.exe");
    let output = Command::new(&installer)
        .args([
            &format!("--datadir={}", layout.datadir.display()),
            "--port=3310",
            &format!("--password={DB_ROOT_PASS}"),
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run mariadb-install-db: {e}"))?;

    if !output.status.success() {
        return Err(format!(
            "mariadb-install-db failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    // The installer writes its own my.ini with build-time paths; the launcher
    // generates data/my.ini for every start, so drop the stale one.
    let _ = std::fs::remove_file(layout.datadir.join("my.ini"));
    log("dev: data directory initialised");
    Ok(())
}

/// Makes sure the database, its user and the schema exist (dev mode only).
pub fn ensure_database(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
) -> Result<(), String> {
    let mysql = layout.mariadb_bin.join("mysql.exe");

    // Create database + application user (idempotent).
    let sql_out = Command::new(&mysql)
        .args([
            "--skip-ssl",
            "-h",
            "127.0.0.1",
            "-P",
            &db_port.to_string(),
            "-u",
            "root",
            &format!("-p{DB_ROOT_PASS}"),
            "-e",
            &envfile::bootstrap_sql(),
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run mysql client: {e}"))?;

    if !sql_out.status.success() {
        return Err(format!(
            "could not create the database/user: {}",
            String::from_utf8_lossy(&sql_out.stderr)
        ));
    }

    // Already migrated?
    let check = Command::new(&mysql)
        .args([
            "--skip-ssl",
            "-h",
            "127.0.0.1",
            "-P",
            &db_port.to_string(),
            "-u",
            "root",
            &format!("-p{DB_ROOT_PASS}"),
            "-N",
            "-B",
            "-e",
            &format!(
                "SELECT COUNT(*) FROM information_schema.tables \
                 WHERE table_schema='{DB_NAME}' AND table_name='migrations'"
            ),
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not query the database: {e}"))?;

    let migrated = String::from_utf8_lossy(&check.stdout).trim() != "0";

    // Migrations are idempotent, so they always run: a development database
    // must pick up the migrations added since the last start.
    log("dev: migrating database...");
    run_artisan(layout, db_port, http_port, pos, &["migrate", "--force"])?;

    if migrated {
        log("dev: database already migrated");
        return Ok(());
    }

    // Fresh dev database: seed it through the app's own artisan.
    log("dev: seeding database...");
    run_artisan(layout, db_port, http_port, pos, &["db:seed", "--force"])?;
    log("dev: database ready");
    Ok(())
}

/// Creates and migrates the SQLite database of a fresh or existing installation.
///
/// Unlike MariaDB there is no server to start first: the database is a file in
/// `data/`. The first boot creates it, runs the migrations and seeds the same
/// starting books a new bundle carries. Later boots only apply new migrations.
pub fn ensure_sqlite_database(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
) -> Result<(), String> {
    std::fs::create_dir_all(&layout.data_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.data_dir.display()))?;

    let fresh = std::fs::metadata(&layout.sqlite_path)
        .map(|metadata| metadata.len() == 0)
        .unwrap_or(true);

    if fresh {
        remove_sqlite_files(layout);

        std::fs::File::create(&layout.sqlite_path)
            .map_err(|e| format!("cannot create {}: {e}", layout.sqlite_path.display()))?;
    }

    log(if fresh {
        "sqlite: creating and migrating the database..."
    } else {
        "sqlite: applying database migrations..."
    });

    if let Err(error) = run_artisan(layout, db_port, http_port, pos, &["migrate", "--force"]) {
        if fresh {
            remove_sqlite_files(layout);
        }
        return Err(error);
    }

    if fresh {
        log("sqlite: seeding the database...");
        if let Err(error) = run_artisan(layout, db_port, http_port, pos, &["db:seed", "--force"]) {
            remove_sqlite_files(layout);
            return Err(error);
        }
    }

    log("sqlite: database ready");
    Ok(())
}

/// Removes the SQLite database file and its write-ahead log sidecars.
///
/// Used when a fresh installation starts over and the setup asks to erase the
/// current database: the next boot creates, migrates and seeds it again.
pub(crate) fn remove_sqlite_files(layout: &Layout) {
    let _ = std::fs::remove_file(&layout.sqlite_path);

    for suffix in ["-wal", "-shm"] {
        let mut name = layout.sqlite_path.clone().into_os_string();
        name.push(suffix);
        let _ = std::fs::remove_file(std::path::PathBuf::from(name));
    }
}

/// Makes sure the app serves the built assets.
///
/// Laravel's `vite()` helper switches to the Vite dev server whenever
/// `public/hot` exists. That file is a leftover from a previous `npm run dev`
/// and would leave the browser pointing at a dev server that is not running
/// (blank page), so it is removed before the app is served.
pub fn ensure_built_assets(layout: &Layout) {
    let hot = layout.app_dir.join("public").join("hot");
    if hot.exists() {
        if std::fs::remove_file(&hot).is_ok() {
            log("removed stale public/hot (the app will use the built assets)");
        }
    }

    let manifest = layout.app_dir.join("public").join("build").join("manifest.json");
    if !manifest.exists() {
        log("WARNING: public/build/manifest.json is missing - run `npm run build` in the app");
    }
}

pub(crate) fn run_artisan(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
    args: &[&str],
) -> Result<(), String> {
    let mut cmd = Command::new(&layout.php_exe);
    cmd.arg(layout.app_dir.join("artisan"));
    cmd.args(args);
    cmd.current_dir(&layout.app_dir);
    for (key, value) in envfile::runtime_env(layout, db_port, http_port, pos) {
        cmd.env(key, value);
    }
    cmd.stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);

    let output = cmd
        .output()
        .map_err(|e| format!("could not run artisan {}: {e}", args.join(" ")))?;

    if !output.status.success() {
        return Err(format!(
            "artisan {} failed:\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// Small pause helper exposed for the readiness retry loop in dev mode.
#[allow(dead_code)]
pub fn settle() {
    std::thread::sleep(Duration::from_millis(200));
}
