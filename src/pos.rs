//! The till configuration: is this installation a master or a client, and if
//! it is a client, which master does it talk to?
//!
//! The launcher owns this state. It lives in `data/pos.conf` next to the
//! database, is written by the till setup and is handed to the application
//! through the generated `.env` and the environment of the PHP process.

use std::path::Path;

/// The port a master serves on, so a till knows where to find it.
pub const MASTER_HTTP_PORT: u16 = 8080;

/// Is this installation the shop's own server or a till that mirrors one?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PosMode {
    /// The shop's own server: it owns the data and the tills sync with it.
    Master,
    /// A till: it mirrors a master and keeps selling when the master is gone.
    Client,
}

impl PosMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PosMode::Master => "master",
            PosMode::Client => "client",
        }
    }

    pub fn parse(value: &str) -> PosMode {
        match value.trim().to_ascii_lowercase().as_str() {
            "client" => PosMode::Client,
            _ => PosMode::Master,
        }
    }
}

/// How often a client pulls from its master, in minutes.
pub const DEFAULT_SYNC_INTERVAL_MINUTES: u32 = 5;

/// The timezone a shop starts with.
///
/// It keeps what an installation wrote before the setting existed: the
/// bundles built so far have run in UTC. A shop sets its own zone once
/// (`TIMEZONE=Asia/Colombo` in `data/pos.conf`, or `--timezone`).
pub const DEFAULT_TIMEZONE: &str = "UTC";

/// Is this a timezone name PHP knows?
///
/// PHP wants an IANA name (`Asia/Colombo`, `UTC`). The value is written into
/// the application's `.env`, so it is checked here as well: a typo must fail
/// loudly at the launcher, not silently in the shop's reports.
pub fn is_valid_timezone(value: &str) -> bool {
    let value = value.trim();

    if value.is_empty() || value.len() > 64 {
        return false;
    }

    if value.eq_ignore_ascii_case("utc") || value.eq_ignore_ascii_case("gmt") {
        return true;
    }

    // Area/City, and the occasional three-part name (America/Argentina/Buenos_Aires).
    let mut parts = value.split('/');

    let area = match parts.next() {
        Some(area) => area,
        None => return false,
    };

    if area.is_empty() || !area.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }

    let mut cities = 0;

    for part in parts {
        if part.is_empty()
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '+')
        {
            return false;
        }

        cities += 1;
    }

    cities > 0
}

/// Where the data of this installation lives.
///
/// SQLite is the default of a fresh installation: it is one file, it needs
/// no server and it survives a restart of the machine. MariaDB is the choice
/// for a shop that needs many tills writing at the same time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DbStorage {
    /// The data lives in `data/infoshop.sqlite`.
    Sqlite,
    /// The data lives in a MariaDB server the launcher starts itself.
    Mysql,
}

impl DbStorage {
    pub fn as_str(self) -> &'static str {
        match self {
            DbStorage::Sqlite => "sqlite",
            DbStorage::Mysql => "mysql",
        }
    }

    pub fn parse(value: &str) -> DbStorage {
        match value.trim().to_ascii_lowercase().as_str() {
            "mysql" | "mariadb" => DbStorage::Mysql,
            _ => DbStorage::Sqlite,
        }
    }
}

/// Everything the launcher knows about the till it runs.
#[derive(Clone)]
pub struct PosConfig {
    pub mode: PosMode,
    /// Was a mode ever chosen? A fresh installation has not chosen one yet,
    /// and the launcher shows the wizard.
    pub mode_chosen: bool,
    /// Where the data of this installation lives.
    pub db_storage: DbStorage,
    /// The timezone of the shop: `Asia/Colombo`, `UTC`, ... Every machine of
    /// the shop must agree, or the same sale falls on different days in the
    /// reports of the master and of the till.
    pub timezone: String,
    /// The url of the master this till mirrors, without a trailing slash.
    pub master_url: Option<String>,
    /// The token that proves this till to its master.
    pub client_token: Option<String>,
    /// The id this till is known by at its master.
    pub client_id: Option<String>,
    /// The store this till sells in.
    pub store_id: Option<u64>,
    /// The register this till invoices under.
    pub register_no: Option<u64>,
    pub sync_interval_minutes: u32,
    /// The name this till carries at its master.
    pub till_name: Option<String>,
    /// The port this installation serves on. A master keeps it, so the tills
    /// can be told where to find it.
    pub http_port: Option<u16>,
}

impl Default for PosConfig {
    fn default() -> Self {
        PosConfig {
            mode: PosMode::Master,
            mode_chosen: false,
            db_storage: DbStorage::Sqlite,
            timezone: DEFAULT_TIMEZONE.to_string(),
            master_url: None,
            client_token: None,
            client_id: None,
            store_id: None,
            register_no: None,
            sync_interval_minutes: DEFAULT_SYNC_INTERVAL_MINUTES,
            till_name: None,
            http_port: None,
        }
    }
}

impl PosConfig {
    /// Reads the configuration. A missing file means "a fresh master".
    pub fn load(path: &Path) -> PosConfig {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(_) => return PosConfig::default(),
        };

        let mut config = PosConfig::default();
        let mut storage_chosen = false;

        for line in contents.lines() {
            // Windows editors like to add a byte order mark; it must not end
            // up in front of the first key.
            let line = line.trim().trim_start_matches('\u{feff}');

            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            let (key, value) = match line.split_once('=') {
                Some((key, value)) => (key.trim(), value.trim()),
                None => continue,
            };

            match key {
                "POS_MODE" => {
                    config.mode = PosMode::parse(value);
                    config.mode_chosen = true;
                }
                "POS_MASTER_URL" => config.master_url = non_empty(value),
                "POS_API_TOKEN" => config.client_token = non_empty(value),
                "POS_CLIENT_ID" => config.client_id = non_empty(value),
                "POS_STORE_ID" => config.store_id = value.parse().ok(),
                "POS_REGISTER_NO" => config.register_no = value.parse().ok(),
                "POS_SYNC_INTERVAL_MINUTES" => {
                    config.sync_interval_minutes = value.parse().unwrap_or(DEFAULT_SYNC_INTERVAL_MINUTES)
                }
                "POS_TILL_NAME" => config.till_name = non_empty(value),
                "POS_HTTP_PORT" => config.http_port = value.parse().ok(),
                "TIMEZONE" => {
                    if is_valid_timezone(value) {
                        config.timezone = value.trim().to_string();
                    }
                }
                "DB_STORAGE" => {
                    config.db_storage = DbStorage::parse(value);
                    storage_chosen = true;
                }
                _ => {}
            }
        }

        // Configurations written before the setting existed keep the mode
        // their data directory shows: a bundle with a MariaDB data directory
        // is a MariaDB installation, everything else is SQLite.
        if !storage_chosen {
            let has_mariadb_data = path
                .parent()
                .map(|dir| dir.join("mysql").exists())
                .unwrap_or(false);

            config.db_storage = if has_mariadb_data {
                DbStorage::Mysql
            } else {
                DbStorage::Sqlite
            };
        }

        if config.sync_interval_minutes == 0 {
            config.sync_interval_minutes = DEFAULT_SYNC_INTERVAL_MINUTES;
        }

        config
    }

    /// Writes the configuration, so it survives a restart.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }

        let mut out = String::from(
            "# InfoShop POS - till configuration.\n\
             # Written by the launcher. Edit it by hand, or use \"Till setup\"\n\
             # in the tray menu.\n",
        );

        for (key, value) in self.env_pairs() {
            out.push_str(&format!("{key}={value}\n"));
        }

        out.push_str(&format!("POS_TILL_NAME={}\n", self.till_name.clone().unwrap_or_default()));

        // Where the data lives: written on every save, so the mode of an
        // installation never changes by accident.
        out.push_str(&format!("DB_STORAGE={}\n", self.db_storage.as_str()));

        // The clock of the shop: the master and every till have to agree, or
        // the same sale falls on different days in the reports.
        out.push_str(&format!("TIMEZONE={}\n", self.timezone));

        std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// The values the application reads from the environment.
    pub fn env_pairs(&self) -> Vec<(String, String)> {
        vec![
            ("POS_MODE".to_string(), self.mode.as_str().to_string()),
            ("POS_MASTER_URL".to_string(), self.master_url.clone().unwrap_or_default()),
            ("POS_API_TOKEN".to_string(), self.client_token.clone().unwrap_or_default()),
            ("POS_CLIENT_ID".to_string(), self.client_id.clone().unwrap_or_default()),
            ("POS_STORE_ID".to_string(), opt_number(self.store_id)),
            ("POS_REGISTER_NO".to_string(), opt_number(self.register_no)),
            (
                "POS_SYNC_INTERVAL_MINUTES".to_string(),
                self.sync_interval_minutes.to_string(),
            ),
            ("POS_HTTP_PORT".to_string(), opt_port(self.http_port)),
        ]
    }

    /// Is a client able to talk to its master?
    pub fn is_ready(&self) -> bool {
        match self.mode {
            PosMode::Master => true,
            PosMode::Client => {
                self.master_url.is_some() && self.client_token.is_some() && self.client_id.is_some()
            }
        }
    }

    /// Forgets the master and becomes a master again.
    pub fn reset(&mut self) {
        self.mode = PosMode::Master;
        self.master_url = None;
        self.client_token = None;
        self.client_id = None;
        self.store_id = None;
        self.register_no = None;
        self.till_name = None;
    }
}

/// What the master said when the till asked whether it can talk to it.
#[derive(Clone, serde::Serialize)]
pub struct ConnectionReport {
    /// Did the till get a clean "yes"?
    pub ok: bool,
    /// The sentence to show the user.
    pub message: String,
}

/// Asks the master whether this till can talk to it.
///
/// The question has two parts: is the master there, and is this token the
/// right one for this till. Each has its own answer, because "cannot reach"
/// and "the token belongs to another till" need very different repairs.
pub fn test_connection(config: &PosConfig) -> ConnectionReport {
    if config.mode == PosMode::Master {
        return ConnectionReport {
            ok: true,
            message: "This installation is the master (standalone) - there is no master to sync with.".to_string(),
        };
    }

    let master_url = match config.master_url.as_deref().map(str::trim) {
        Some(url) if !url.is_empty() => url.trim_end_matches('/').to_string(),
        _ => {
            return ConnectionReport {
                ok: false,
                message: "This till has no master yet - give the address of the master first.".to_string(),
            }
        }
    };

    // Is the master there at all?
    match crate::http::get_json(&format!("{master_url}/api/sync/health")) {
        Ok(response) if response.status == 200 => {}
        Ok(response) => {
            return ConnectionReport {
                ok: false,
                message: format!(
                    "The master at {master_url} answered with status {}. That is not an InfoShop master.",
                    response.status
                ),
            }
        }
        Err(message) => {
            return ConnectionReport {
                ok: false,
                message: format!("Cannot reach the master at {master_url}: {message}"),
            }
        }
    }

    // Is the token good, and is it this till's token?
    let token = match config.client_token.as_deref().map(str::trim) {
        Some(token) if !token.is_empty() => token.to_string(),
        _ => {
            return ConnectionReport {
                ok: false,
                message: "This till has no token yet.".to_string(),
            }
        }
    };

    let authorization = format!("Bearer {token}");
    let client_id = config.client_id.clone().unwrap_or_default();

    let mut headers: Vec<(&str, &str)> = vec![("Authorization", authorization.as_str())];
    if !client_id.is_empty() {
        headers.push(("X-Client-Id", client_id.as_str()));
    }

    let response = match crate::http::get_json_with_headers(
        &format!("{master_url}/api/sync/verify"),
        &headers,
    ) {
        Ok(response) => response,
        Err(message) => {
            return ConnectionReport {
                ok: false,
                message: format!("Cannot reach the master at {master_url}: {message}"),
            }
        }
    };

    match response.status {
        200 => {
            let who = crate::http::json_field(&response.body, "name")
                .filter(|name| !name.trim().is_empty())
                .or_else(|| crate::http::json_field(&response.body, "email"))
                .filter(|email| !email.trim().is_empty())
                .unwrap_or_else(|| "the till".to_string());

            ConnectionReport {
                ok: true,
                message: format!("The master is reachable and the token is valid (as {who})."),
            }
        }
        401 => ConnectionReport {
            ok: false,
            message: master_message(&response.body)
                .unwrap_or_else(|| "The token is invalid or expired.".to_string()),
        },
        403 => ConnectionReport {
            ok: false,
            message: master_message(&response.body)
                .unwrap_or_else(|| "The token belongs to another till.".to_string()),
        },
        404 => ConnectionReport {
            ok: false,
            message: format!(
                "The master at {master_url} has no sync API - it is an older master without tills."
            ),
        },
        status => ConnectionReport {
            ok: false,
            message: format!("The master answered with status {status}."),
        },
    }
}

/// The message the master sent with its refusal.
fn master_message(body: &str) -> Option<String> {
    crate::http::json_field(body, "message")
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty())
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();

    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn opt_number(value: Option<u64>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

fn opt_port(value: Option<u16>) -> String {
    match value {
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_means_a_fresh_master() {
        let config = PosConfig::load(Path::new("does-not-exist.conf"));

        assert_eq!(config.mode, PosMode::Master);
        assert!(config.master_url.is_none());
        assert!(config.is_ready());
    }

    #[test]
    fn the_configuration_survives_a_restart() {
        let path = std::env::temp_dir().join("infoshop-pos-test.conf");

        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some("http://192.168.1.10:8080".to_string());
        config.client_token = Some("1|secret".to_string());
        config.client_id = Some("abc-123".to_string());
        config.store_id = Some(2);
        config.register_no = Some(7);
        config.till_name = Some("Till 1".to_string());
        config.save(&path).expect("the configuration should be written");

        let loaded = PosConfig::load(&path);

        assert_eq!(loaded.mode, PosMode::Client);
        assert_eq!(loaded.master_url.as_deref(), Some("http://192.168.1.10:8080"));
        assert_eq!(loaded.client_token.as_deref(), Some("1|secret"));
        assert_eq!(loaded.client_id.as_deref(), Some("abc-123"));
        assert_eq!(loaded.store_id, Some(2));
        assert_eq!(loaded.register_no, Some(7));
        assert_eq!(loaded.till_name.as_deref(), Some("Till 1"));
        assert!(loaded.is_ready());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_client_without_a_token_is_not_ready() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some("http://192.168.1.10:8080".to_string());

        assert!(!config.is_ready());
    }

    #[test]
    fn resetting_makes_the_installation_a_master_again() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some("http://192.168.1.10:8080".to_string());
        config.client_token = Some("1|secret".to_string());
        config.client_id = Some("abc-123".to_string());

        config.reset();

        assert_eq!(config.mode, PosMode::Master);
        assert!(config.master_url.is_none());
        assert!(config.client_token.is_none());
        assert!(config.client_id.is_none());
    }

    #[test]
    fn the_storage_of_the_data_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-storage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the test directory");
        let path = dir.join("pos.conf");

        let mut config = PosConfig::default();
        assert_eq!(config.db_storage, DbStorage::Sqlite);
        config.db_storage = DbStorage::Mysql;
        config.save(&path).expect("the configuration should be written");

        assert_eq!(PosConfig::load(&path).db_storage, DbStorage::Mysql);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_configuration_with_a_mariadb_directory_stays_on_mariadb() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-old-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mysql")).expect("cannot create the test directory");
        let path = dir.join("pos.conf");
        std::fs::write(&path, "POS_MODE=master\n").expect("cannot write the configuration");

        assert_eq!(PosConfig::load(&path).db_storage, DbStorage::Mysql);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_installation_uses_sqlite() {
        let config = PosConfig::load(Path::new("does-not-exist.conf"));

        assert_eq!(config.db_storage, DbStorage::Sqlite);
    }

    #[test]
    fn the_timezone_of_the_shop_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-tz-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the test directory");
        let path = dir.join("pos.conf");

        let mut config = PosConfig::default();
        assert_eq!(config.timezone, DEFAULT_TIMEZONE);
        config.timezone = "Asia/Colombo".to_string();
        config.save(&path).expect("the configuration should be written");

        assert_eq!(PosConfig::load(&path).timezone, "Asia/Colombo");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_configuration_keeps_the_utc_of_its_data() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-tz-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the test directory");
        let path = dir.join("pos.conf");
        std::fs::write(&path, "POS_MODE=master\n").expect("cannot write the configuration");

        assert_eq!(PosConfig::load(&path).timezone, "UTC");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_timezone_name_is_checked_before_it_reaches_the_application() {
        for good in ["UTC", "utc", "Asia/Colombo", "America/Argentina/Buenos_Aires", "Etc/GMT+5"] {
            assert!(is_valid_timezone(good), "{good} should be accepted");
        }

        for bad in ["", "Colombo", "Asia/", "/Colombo", "Asia Colombo", "Asia/Colombo; rm -rf /"] {
            assert!(!is_valid_timezone(bad), "{bad} should be refused");
        }
    }

    #[test]
    fn a_master_has_nothing_to_sync_with() {
        let report = test_connection(&PosConfig::default());

        assert!(report.ok);
        assert!(report.message.contains("standalone"));
    }

    #[test]
    fn a_till_without_a_master_is_not_connected() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;

        let report = test_connection(&config);

        assert!(!report.ok);
        assert!(report.message.contains("no master"));
    }

    #[test]
    fn a_till_asks_the_master_whether_it_may_sync() {
        let master = mock_master();
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some(master.clone());
        config.client_token = Some("good".to_string());
        config.client_id = Some("abc-123".to_string());

        let report = test_connection(&config);

        assert!(report.ok, "the report says: {}", report.message);
        assert!(report.message.contains("Ada"));
    }

    #[test]
    fn a_till_that_borrows_the_token_of_another_till_is_refused() {
        let master = mock_master();
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some(master.clone());
        config.client_token = Some("other".to_string());
        config.client_id = Some("abc-123".to_string());

        let report = test_connection(&config);

        assert!(!report.ok);
        assert!(report.message.contains("another till"), "the report says: {}", report.message);
    }

    /// A master that answers the two questions the test connection asks.
    fn mock_master() -> String {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").expect("cannot bind");
        let port = listener.local_addr().unwrap().port();

        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = match stream {
                    Ok(stream) => stream,
                    Err(_) => break,
                };

                let mut request = Vec::new();
                let mut buffer = [0u8; 1024];

                loop {
                    let read = match stream.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(_) => break,
                    };

                    request.extend_from_slice(&buffer[..read]);

                    let text = String::from_utf8_lossy(&request).to_string();

                    if text.contains("\r\n\r\n") {
                        let length = text
                            .split("\r\n")
                            .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|line| line.split(':').nth(1))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);

                        if request.len() >= text.find("\r\n\r\n").unwrap() + 4 + length {
                            break;
                        }
                    }
                }

                let text = String::from_utf8_lossy(&request).to_string();
                let is_health = text.starts_with("GET /api/sync/health");

                let (status, body) = if is_health {
                    ("200 OK", "{\"status\":\"ok\"}".to_string())
                } else if text.contains("Bearer good") {
                    (
                        "200 OK",
                        "{\"status\":\"success\",\"user\":{\"name\":\"Ada\"}}".to_string(),
                    )
                } else if text.contains("Bearer other") {
                    (
                        "403 Forbidden",
                        "{\"status\":\"error\",\"message\":\"This token belongs to another till.\"}"
                            .to_string(),
                    )
                } else {
                    (
                        "401 Unauthorized",
                        "{\"status\":\"error\",\"message\":\"Unauthenticated.\"}".to_string(),
                    )
                };

                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );

                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });

        format!("http://127.0.0.1:{port}")
    }
}
