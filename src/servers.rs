//! Starts and stops the bundled MariaDB and PHP processes.

use crate::layout::{Layout, DB_NAME, DB_PASS, DB_ROOT_PASS, DB_USER};
use crate::pos::{PosConfig, PosMode};
use crate::util::{self, log};
use std::fs::OpenOptions;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RUNNING_MARKER: &str = "running.marker";

pub struct Servers {
    layout: Layout,
    db_port: u16,
    http_port: u16,
    mysql: Option<Child>,
    php: Option<Child>,
    stopped: bool,
}

/// Stops a MariaDB that an earlier run left behind.
///
/// When the launcher is killed, its database keeps running and holds the data
/// directory; the next start would fail with "the data file must be writable".
/// The leftover server is asked to shut down first, so that it can finish
/// writing, and is killed when it does not.
pub fn stop_leftover_mysql(layout: &Layout) {
    let Some((pid_file, pid)) = leftover_pid(layout) else {
        return;
    };

    if !process_alive(pid) {
        // The process is gone; only the file is left over.
        let _ = std::fs::remove_file(&pid_file);
        return;
    }

    log(&format!(
        "a MariaDB from an earlier run is still running (process {pid}) - stopping it"
    ));

    // Ask it to shut down cleanly, on the port it was started with.
    if let Some(port) = port_from_my_ini(layout) {
        let admin = layout.mariadb_bin.join("mysqladmin.exe");
        let _ = Command::new(admin)
            .args([
                "--skip-ssl",
                "-h",
                "127.0.0.1",
                "-P",
                &port.to_string(),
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
    }

    // Give it a few seconds to exit.
    for _ in 0..20 {
        if !process_alive(pid) {
            let _ = std::fs::remove_file(&pid_file);
            log("the leftover MariaDB has stopped");
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    // It did not want to stop: kill it.
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();

    std::thread::sleep(Duration::from_millis(500));
    let _ = std::fs::remove_file(&pid_file);
    log("the leftover MariaDB was killed");
}

/// The pid file of a MariaDB in the data directory, with the process id.
fn leftover_pid(layout: &Layout) -> Option<(std::path::PathBuf, u32)> {
    let entries = std::fs::read_dir(&layout.datadir).ok()?;

    for entry in entries.flatten() {
        let path = entry.path();

        if path.extension().and_then(|e| e.to_str()) != Some("pid") {
            continue;
        }

        if let Ok(contents) = std::fs::read_to_string(&path) {
            if let Ok(pid) = contents.trim().parse::<u32>() {
                return Some((path, pid));
            }
        }
    }

    None
}

/// The port the last MariaDB of this installation was started with.
fn port_from_my_ini(layout: &Layout) -> Option<u16> {
    let contents = std::fs::read_to_string(&layout.my_ini).ok()?;

    for line in contents.lines() {
        let line = line.trim();

        if let Some(port) = line.strip_prefix("port=") {
            if let Ok(port) = port.trim().parse::<u16>() {
                return Some(port);
            }
        }
    }

    None
}

/// Is this process still running?
fn process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);

        if handle.is_null() {
            return false;
        }

        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);

        ok && code == STILL_ACTIVE as u32
    }
}

impl Servers {
    pub fn start(
        layout: &Layout,
        db_port: u16,
        http_port: u16,
        bind_address: &str,
        pos: &PosConfig,
    ) -> Result<Self, String> {
        let marker = layout.data_dir.join(RUNNING_MARKER);

        if marker.exists() {
            log("the previous InfoShop shutdown was not clean - checking for a leftover MariaDB");
            let _ = std::fs::remove_file(&marker);
        }

        let mut servers = Servers {
            layout: layout.clone(),
            db_port,
            http_port,
            mysql: None,
            php: None,
            stopped: false,
        };

        // Only a MariaDB installation needs the database server. A SQLite
        // installation keeps its data in a file and must not wait for a
        // server that is never started.
        if pos.db_storage == crate::pos::DbStorage::Mysql {
            servers.start_mysql()?;
        } else {
            log("this installation keeps its data in a SQLite file - MariaDB is not started");
        }

        servers.start_php(bind_address, pos)?;

        let _ = std::fs::create_dir_all(&layout.data_dir);
        let _ = std::fs::write(&marker, b"1");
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

    fn start_php(&mut self, bind_address: &str, pos: &PosConfig) -> Result<(), String> {
        let out = log_file(&self.layout.logs_dir.join("php.out.log"));
        let err = log_file(&self.layout.logs_dir.join("php.err.log"));
        let addr = format!("{bind_address}:{}", self.http_port);
        log(&format!("starting PHP on {addr}"));

        let mut cmd = Command::new(&self.layout.php_exe);
        cmd.args(["-S", &addr, "-t", "public", &self.layout.router_arg()])
            .current_dir(&self.layout.app_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .creation_flags(CREATE_NO_WINDOW);

        // A master serves the counters as well as its own window. The built-in
        // server takes one request at a time, so it gets a few workers to
        // answer the counters while the shop keeps working.
        if pos.mode == PosMode::Master {
            cmd.env("PHP_CLI_SERVER_WORKERS", "4");
        }

        for (key, value) in crate::envfile::runtime_env(&self.layout, self.db_port, self.http_port, pos) {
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
        if self.stopped {
            return;
        }

        self.stopped = true;
        let marker = self.layout.data_dir.join(RUNNING_MARKER);

        // 1. Stop PHP first. It is the process that writes to the database.
        // Give an in-flight request a moment to finish, then stop it and wait
        // until it has exited before touching MariaDB.
        if let Some(mut child) = self.php.take() {
            log("stopping PHP (letting active requests finish)");
            std::thread::sleep(Duration::from_millis(400));
            let _ = child.kill();

            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
            log("PHP stopped");
        }

        // 2. Ask MariaDB to shut down cleanly, then wait for it to flush and
        // exit. Only force it when it does not stop in time.
        let mut clean = true;

        if self.mysql.is_some() {
            if self.db_ok() {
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
            } else {
                log("MariaDB is not accepting connections; waiting for its process");
            }

            if let Some(mut child) = self.mysql.take() {
                let deadline = Instant::now() + Duration::from_secs(20);
                let mut exited = false;

                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            exited = true;
                            break;
                        }
                        Ok(None) if Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(250));
                        }
                        _ => break,
                    }
                }

                if exited {
                    log("MariaDB stopped cleanly");
                } else {
                    clean = false;
                    log("MariaDB did not stop in time - forcing it to close");
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }

        if clean {
            let _ = std::fs::remove_file(&marker);
        } else {
            log("the shutdown was not clean; the next start will check for a leftover MariaDB");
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
