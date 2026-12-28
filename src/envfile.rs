//! Generates the runtime files the bundle needs:
//!   * `app/.env`      - Laravel config with the dynamic ports
//!   * `data/my.ini`   - MariaDB config with the dynamic port and real paths
//!                       (MariaDB mode only)

use crate::layout::{Layout, DB_NAME, DB_PASS, DB_USER};
use crate::pos::{DbStorage, PosConfig};
use crate::util;
use std::path::Path;

/// Writes `app/.env` from `launcher.env`, substituting the port placeholders.
///
/// In development mode the application's own `.env` is left untouched; the
/// settings are passed to PHP through environment variables instead.
pub fn write_env(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
) -> Result<(), String> {
    if layout.dev_mode {
        return Ok(());
    }
    let template = std::fs::read_to_string(&layout.env_template)
        .map_err(|e| format!("cannot read launcher.env: {e}"))?;

    let contents = template
        .replace("__DB_PORT__", &db_port.to_string())
        .replace("__HTTP_PORT__", &http_port.to_string());

    let env_path = layout.app_dir.join(".env");

    std::fs::write(&env_path, contents).map_err(|e| format!("cannot write app/.env: {e}"))?;

    // The clock of the shop: the timezone in `pos.conf` is the one the
    // application and its database run in, on the master and on every counter.
    write_timezone(&env_path, &pos.timezone)?;

    // SQLite is a file, and the file lives in data/: the template's MariaDB
    // credentials have to make way for it. MariaDB mode keeps the template.
    if pos.db_storage == DbStorage::Sqlite {
        write_sqlite_db_block(&env_path, layout)?;
    }

    // The counter configuration is not part of the template: it belongs to this
    // installation and is written on every start.
    write_pos_block(&env_path, pos, http_port)
}

/// Rewrites the parts of the generated `.env` that come from `data/pos.conf`.
///
/// The running PHP server reads `.env` on every request, so calling this after
/// a setup change makes the new certificate setting or timezone apply without
/// restarting the launcher. A development tree keeps its own `.env`; there the
/// settings travel through the process environment instead.
pub fn sync_env(layout: &Layout, pos: &PosConfig, http_port: u16) -> Result<(), String> {
    if layout.dev_mode {
        return Ok(());
    }

    let env_path = layout.app_dir.join(".env");

    if !env_path.exists() {
        return Ok(());
    }

    write_timezone(&env_path, &pos.timezone)?;
    write_pos_block(&env_path, pos, http_port)
}

/// Puts the timezone of the shop into the generated `.env`.
fn write_timezone(path: &Path, timezone: &str) -> Result<(), String> {
    let contents = std::fs::read_to_string(path).map_err(|e| format!("cannot read app/.env: {e}"))?;

    let mut lines: Vec<String> = contents
        .lines()
        .filter(|line| !line.trim_start().starts_with("APP_TIMEZONE="))
        .map(|line| line.to_string())
        .collect();

    lines.push(format!("APP_TIMEZONE={timezone}"));

    std::fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot write app/.env: {e}"))
}

/// Replaces the database block of the generated `.env` with the SQLite one.
fn write_sqlite_db_block(path: &Path, layout: &Layout) -> Result<(), String> {
    let contents = std::fs::read_to_string(path).map_err(|e| format!("cannot read app/.env: {e}"))?;

    let mut lines: Vec<String> = contents
        .lines()
        .filter(|line| !line.trim_start().starts_with("DB_"))
        .map(|line| line.to_string())
        .collect();

    lines.push(String::new());
    lines.push("# --- Database (SQLite, written by the launcher) ---".to_string());
    lines.push("DB_CONNECTION=sqlite".to_string());
    lines.push(format!(
        "DB_DATABASE=\"{}\"",
        layout
            .sqlite_path
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    ));
    lines.push("DB_FOREIGN_KEYS=true".to_string());

    std::fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot write app/.env: {e}"))
}

/// Writes the counter configuration into the generated `.env`.
fn write_pos_block(path: &Path, pos: &PosConfig, http_port: u16) -> Result<(), String> {
    let contents = std::fs::read_to_string(path).map_err(|e| format!("cannot read app/.env: {e}"))?;

    let mut lines: Vec<String> = contents
        .lines()
        .filter(|line| !line.trim_start().starts_with("POS_"))
        .map(|line| line.to_string())
        .collect();

    lines.push(String::new());
    lines.push("# --- InfoShop POS (written by the launcher) ---".to_string());

    for (key, value) in pos.env_pairs() {
        lines.push(format!("{key}=\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")));
    }

    // The address the counters of the shop reach this machine at. The setup
    // codes of the Counters page carry it (unless the shop owner set a public
    // address there). A counter binds to 127.0.0.1, so it only reads it as the
    // default it would show.
    lines.push(format!("POS_SHOP_URL=\"{}\"", util::lan_address(http_port)));

    std::fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot write app/.env: {e}"))
}

/// Environment variables handed to every PHP process the launcher spawns.
/// Passing them explicitly keeps the launcher independent of any `.env` on
/// disk (development mode reuses the developer's own `.env` for everything
/// else).
pub fn runtime_env(
    layout: &Layout,
    db_port: u16,
    http_port: u16,
    pos: &PosConfig,
) -> Vec<(String, String)> {
    let dev_mode = layout.dev_mode;

    let mut pairs: Vec<(&str, String)> = vec![
        ("APP_ENV", "production".to_string()),
        ("APP_DEBUG", "false".to_string()),
        ("APP_URL", format!("http://127.0.0.1:{http_port}")),
    ];

    // The clock of the shop. Every machine runs in the same zone so the same
    // sale falls on the same day on the counter and on the master. In a bundle
    // `.env` carries it (see `sync_env`) so a changed setting is read on the
    // next request; in development the application's `.env` is left alone and
    // the environment has to carry it.
    if dev_mode {
        pairs.push(("APP_TIMEZONE", pos.timezone.clone()));
    }

    match pos.db_storage {
        DbStorage::Sqlite => {
            pairs.push(("DB_CONNECTION", "sqlite".to_string()));
            pairs.push(("DB_DATABASE", layout.sqlite_path.to_string_lossy().into_owned()));
            pairs.push(("DB_FOREIGN_KEYS", "true".to_string()));
        }
        DbStorage::Mysql => {
            pairs.push(("DB_CONNECTION", "mysql".to_string()));
            pairs.push(("DB_HOST", "127.0.0.1".to_string()));
            pairs.push(("DB_PORT", db_port.to_string()));
            pairs.push(("DB_DATABASE", DB_NAME.to_string()));
            pairs.push(("DB_USERNAME", DB_USER.to_string()));
            pairs.push(("DB_PASSWORD", DB_PASS.to_string()));
        }
    }

    pairs.extend([
        ("SESSION_DRIVER", "file".to_string()),
        ("SESSION_SECURE_COOKIE", "false".to_string()),
        ("SESSION_SAME_SITE", "lax".to_string()),
        ("CACHE_STORE", "file".to_string()),
        ("QUEUE_CONNECTION", "sync".to_string()),
        // The launcher serves with docroot = public/, so image URLs must not
        // carry the cPanel-style "public/" prefix.
        ("PUBLIC_PATH_PREFIX", String::new()),
    ]);

    let mut all: Vec<(String, String)> = pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();

    if dev_mode {
        // A development tree keeps its own `.env`: the launcher passes the
        // counter configuration and the startup address through the
        // environment instead.
        all.push(("POS_SHOP_URL".to_string(), util::lan_address(http_port)));
        all.extend(pos.env_pairs());
    }

    all
}

pub fn write_my_ini(layout: &Layout, db_port: u16) -> Result<(), String> {
    let ini = format!(
        "[mysqld]\n\
         basedir={base}\n\
         datadir={data}\n\
         port={port}\n\
         bind-address=127.0.0.1\n\
         skip-name-resolve\n\
         character-set-server=utf8mb4\n\
         collation-server=utf8mb4_unicode_ci\n\
         default-storage-engine=InnoDB\n\
         innodb-buffer-pool-size=64M\n\
         innodb_log_file_size=32M\n\
         max-connections=50\n\
         skip-ssl\n\
         log-error={log}\n\
         \n\
         [client]\n\
         port={port}\n",
        base = forward(&layout.root.join("mariadb")),
        data = forward(&layout.datadir),
        port = db_port,
        log = forward(&layout.logs_dir.join("mariadb.err")),
    );

    std::fs::create_dir_all(&layout.data_dir)
        .map_err(|e| format!("cannot create data dir: {e}"))?;
    std::fs::create_dir_all(&layout.logs_dir)
        .map_err(|e| format!("cannot create log dir: {e}"))?;

    std::fs::write(&layout.my_ini, ini).map_err(|e| format!("cannot write my.ini: {e}"))
}

fn forward(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// SQL statements creating the application database and user. Used by the
/// packaging script; kept here so credentials live in one place.
#[allow(dead_code)]
pub fn bootstrap_sql() -> String {
    format!(
        "CREATE DATABASE IF NOT EXISTS `{db}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;\n\
         CREATE USER IF NOT EXISTS '{user}'@'127.0.0.1' IDENTIFIED BY '{pass}';\n\
         CREATE USER IF NOT EXISTS '{user}'@'localhost' IDENTIFIED BY '{pass}';\n\
         GRANT ALL PRIVILEGES ON `{db}`.* TO '{user}'@'127.0.0.1';\n\
         GRANT ALL PRIVILEGES ON `{db}`.* TO '{user}'@'localhost';\n\
         FLUSH PRIVILEGES;",
        db = DB_NAME,
        user = DB_USER,
        pass = DB_PASS
    )
}
