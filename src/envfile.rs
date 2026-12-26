//! Generates the runtime files the bundle needs:
//!   * `app/.env`      - Laravel config with the dynamic ports
//!   * `data/my.ini`   - MariaDB config with the dynamic port and real paths

use crate::layout::{Layout, DB_NAME, DB_PASS, DB_USER};
use std::path::Path;

/// Writes `app/.env` from `launcher.env`, substituting the port placeholders.
///
/// In development mode the application's own `.env` is left untouched; the
/// settings are passed to PHP through environment variables instead.
pub fn write_env(layout: &Layout, db_port: u16, http_port: u16) -> Result<(), String> {
    if layout.dev_mode {
        return Ok(());
    }
    let template = std::fs::read_to_string(&layout.env_template)
        .map_err(|e| format!("cannot read launcher.env: {e}"))?;

    let contents = template
        .replace("__DB_PORT__", &db_port.to_string())
        .replace("__HTTP_PORT__", &http_port.to_string());

    std::fs::write(layout.app_dir.join(".env"), contents)
        .map_err(|e| format!("cannot write app/.env: {e}"))
}

/// Environment variables handed to every PHP process the launcher spawns.
/// Passing them explicitly keeps the launcher independent of any `.env` on
/// disk (development mode reuses the developer's own `.env` for everything
/// else).
pub fn runtime_env(db_port: u16, http_port: u16) -> Vec<(String, String)> {
    let pairs = [
        ("APP_ENV", "production".to_string()),
        ("APP_DEBUG", "false".to_string()),
        ("APP_URL", format!("http://127.0.0.1:{http_port}")),
        ("DB_CONNECTION", "mysql".to_string()),
        ("DB_HOST", "127.0.0.1".to_string()),
        ("DB_PORT", db_port.to_string()),
        ("DB_DATABASE", DB_NAME.to_string()),
        ("DB_USERNAME", DB_USER.to_string()),
        ("DB_PASSWORD", DB_PASS.to_string()),
        ("SESSION_DRIVER", "file".to_string()),
        ("SESSION_SECURE_COOKIE", "false".to_string()),
        ("SESSION_SAME_SITE", "lax".to_string()),
        ("CACHE_STORE", "file".to_string()),
        ("QUEUE_CONNECTION", "sync".to_string()),
        // The launcher serves with docroot = public/, so image URLs must not
        // carry the cPanel-style "public/" prefix.
        ("PUBLIC_PATH_PREFIX", String::new()),
    ];
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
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
