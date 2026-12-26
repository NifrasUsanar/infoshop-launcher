//! Starts and stops the bundled MariaDB and PHP processes.

use crate::layout::{Layout, DB_NAME, DB_PASS, DB_ROOT_PASS, DB_USER};
use crate::util::{self, log};
use std::fs::OpenOptions;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Servers {
    layout: Layout,
    db_port: u16,
    http_port: u16,
    mysql: Option<Child>,
    php: Option<Child>,
}

impl Servers {
    pub fn start(layout: &Layout, db_port: u16, http_port: u16) -> Result<Self, String> {
        let mut servers = Servers {
            layout: layout.clone(),
            db_port,
            http_port,
            mysql: None,
            php: None,
        };

        servers.start_mysql()?;
        servers.start_php()?;
        Ok(servers)
    }

    fn start_mysql(&mut self) -> Result<(), String> {
        let exe = self.layout.mariadb_bin.join("mysqld.exe");
        let defaults = format!("--defaults-file={}", self.layout.my_ini.display());
        log(&format!("starting MariaDB on port {} ({})", self.db_port, exe.display()));

        let out = log_file(&self.layout.logs_dir.join("mysqld.out.log"));
        let err = log_file(&self.layout.logs_dir.join("mysqld.err.log"));

        let child = Command::new(&exe)
            .arg(&defaults)
            .current_dir(&self.layout.mariadb_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("could not start MariaDB ({}): {e}", exe.display()))?;

        self.mysql = Some(child);

        if !util::port_open(self.db_port, Duration::from_secs(45)) {
            return Err(format!(
                "MariaDB did not start on port {} within 45s. See data/logs/mysqld.err.log",
                self.db_port
            ));
        }

        if !self.mysql_alive() {
            return Err(format!(
                "MariaDB exited during startup. See data/logs/mariadb.err / mysqld.err.log"
            ));
        }

        log("MariaDB is ready");
        Ok(())
    }

    fn start_php(&mut self) -> Result<(), String> {
        let out = log_file(&self.layout.logs_dir.join("php.out.log"));
        let err = log_file(&self.layout.logs_dir.join("php.err.log"));
        let addr = format!("127.0.0.1:{}", self.http_port);
        log(&format!("starting PHP on {addr}"));

        let mut cmd = Command::new(&self.layout.php_exe);
        cmd.args(["-S", &addr, "-t", "public", &self.layout.router_arg()])
            .current_dir(&self.layout.app_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .creation_flags(CREATE_NO_WINDOW);

        for (key, value) in crate::envfile::runtime_env(self.db_port, self.http_port) {
            cmd.env(key, value);
        }

        // Put the bundled MariaDB tools (mysqldump, mysql, mysqladmin) on PATH so
        // the app's `exec('mysqldump ...')` backup endpoint works in the bundle.
        let mut path = self.layout.mariadb_bin.clone().into_os_string();
        if let Some(existing) = std::env::var_os("PATH") {
            path.push(";");
            path.push(existing);
        }
        cmd.env("PATH", path);

        let child = cmd
            .spawn()
            .map_err(|e| format!("could not start PHP: {e}"))?;

        self.php = Some(child);

        if !util::http_ready(self.http_port, Duration::from_secs(30)) {
            return Err(format!(
                "PHP server did not answer on port {} within 30s. See data/logs/php.err.log",
                self.http_port
            ));
        }

        log("PHP is ready");
        Ok(())
    }

    fn mysql_alive(&mut self) -> bool {
        match self.mysql.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Returns true when MariaDB is accepting connections.
    pub fn db_ok(&self) -> bool {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], self.db_port));
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_ok()
    }

    pub fn stop(&mut self) {
        // Ask MariaDB to shut down cleanly first; fall back to killing it.
        if self.mysql.is_some() && self.db_ok() {
            let admin = self.layout.mariadb_bin.join("mysqladmin.exe");
            let status = Command::new(admin)
                .args([
                    "--skip-ssl",
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &self.db_port.to_string(),
                    "-u",
                    "root",
                    &format!("-p{DB_ROOT_PASS}"),
                    "shutdown",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();

            log(&format!("mysqladmin shutdown -> {status:?}"));
        }

        if let Some(mut child) = self.mysql.take() {
            // Give it a few seconds to exit, then force kill.
            for _ in 0..40 {
                if let Ok(Some(_)) = child.try_wait() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            let _ = child.kill();
            let _ = child.wait();
        }

        if let Some(mut child) = self.php.take() {
            let _ = child.kill();
            let _ = child.wait();
            log("PHP stopped");
        }
    }
}

impl Drop for Servers {
    fn drop(&mut self) {
        self.stop();
    }
}

fn log_file(path: &std::path::Path) -> std::fs::File {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match OpenOptions::new().create(true).append(true).open(path) {
        Ok(f) => f,
        Err(_) => {
            // Fall back to a temp file so spawning never fails on redirect issues.
            let tmp = std::env::temp_dir().join("infoshop-launcher-null.log");
            OpenOptions::new().create(true).append(true).open(tmp).unwrap_or_else(|_| {
                unreachable!("cannot open fallback log file")
            })
        }
    }
}

// Silence unused import warnings if the constants are only used in envfile.
#[allow(dead_code)]
fn _unused() {
    let _ = (DB_NAME, DB_USER, DB_PASS);
}
