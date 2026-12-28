//! The counter configuration: is this installation a master or a client, and if
//! it is a client, which master does it talk to?
//!
//! The launcher owns this state. It lives in `data/pos.conf` next to the
//! database, is written by the counter setup and is handed to the application
//! through the generated `.env` and the environment of the PHP process.

use crate::setupcode::SetupCode;
use std::path::Path;

/// The port a master serves on, so a counter knows where to find it.
pub const MASTER_HTTP_PORT: u16 = 8080;

/// Is this installation the shop's own server or a counter that mirrors one?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PosMode {
    /// The shop's own server: it owns the data and the counters sync with it.
    Master,
    /// A counter: it mirrors a master and keeps selling when the master is gone.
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
/// for a shop that needs many counters writing at the same time.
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

/// Everything the launcher knows about the counter it runs.
#[derive(Clone)]
pub struct PosConfig {
    pub mode: PosMode,
    /// Was a mode ever chosen? A fresh installation has not chosen one yet,
    /// and the launcher opens the setup window.
    pub mode_chosen: bool,
    /// Where the data of this installation lives.
    pub db_storage: DbStorage,
    /// Has the storage ever been written down? A fresh installation has not
    /// chosen yet, and the bundle it came in decides.
    pub storage_chosen: bool,
    /// The timezone of the shop: `Asia/Colombo`, `UTC`, ... Every machine of
    /// the shop must agree, or the same sale falls on different days in the
    /// reports of the master and of the counter.
    pub timezone: String,
    /// The url of the master this counter mirrors, without a trailing slash.
    pub master_url: Option<String>,
    /// The token that proves this counter to its master.
    pub client_token: Option<String>,
    /// The id this counter is known by at its master.
    pub client_id: Option<String>,
    /// The store this counter sells in.
    pub store_id: Option<u64>,
    /// The register this counter invoices under.
    pub register_no: Option<u64>,
    pub sync_interval_minutes: u32,
    /// The name this counter carries at its master.
    pub counter_name: Option<String>,
    /// The port this installation serves on. A master keeps it, so the counters
    /// can be told where to find it.
    pub http_port: Option<u16>,
    /// Must the certificate of an HTTPS master be one this machine trusts?
    ///
    /// A counter that talks to a master with a self-signed certificate cannot
    /// be sure it is talking to its own master, so the check is on by default.
    /// The shop owner may turn it off for a master of their own; the choice
    /// is written into the `.env` as well, so the application's own sync
    /// client behaves the same way.
    pub verify_tls: bool,
}

impl Default for PosConfig {
    fn default() -> Self {
        PosConfig {
            mode: PosMode::Master,
            mode_chosen: false,
            db_storage: DbStorage::Sqlite,
            storage_chosen: false,
            timezone: DEFAULT_TIMEZONE.to_string(),
            master_url: None,
            client_token: None,
            client_id: None,
            store_id: None,
            register_no: None,
            sync_interval_minutes: DEFAULT_SYNC_INTERVAL_MINUTES,
            counter_name: None,
            http_port: None,
            verify_tls: true,
        }
    }
}

impl PosConfig {
    /// Reads the configuration. A missing file means "a fresh master".
    pub fn load(path: &Path) -> PosConfig {
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            // A fresh installation has no configuration yet. The storage is
            // still decided by the data directory: a bundle that carries a
            // MariaDB data directory is a MariaDB installation.
            Err(_) => {
                let mut config = PosConfig::default();
                config.db_storage = storage_from_data_dir(path);
                return config;
            }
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
                // The old key of an installation that was set up before the
                // counters were called that way still works.
                "POS_COUNTER_NAME" | "POS_TILL_NAME" => config.counter_name = non_empty(value),
                "POS_HTTP_PORT" => config.http_port = value.parse().ok(),
                // "false" means the shop owner accepted that the certificate of
                // the master proves nothing about who it is.
                "POS_VERIFY_TLS" => config.verify_tls = !is_off(value),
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
            config.db_storage = storage_from_data_dir(path);
        }

        config.storage_chosen = storage_chosen;

        if config.sync_interval_minutes == 0 {
            config.sync_interval_minutes = DEFAULT_SYNC_INTERVAL_MINUTES;
        }

        config
    }

    /// Uses the bundle's storage when this installation has not chosen one.
    ///
    /// A fresh installation starts with the storage the bundle carries (MariaDB
    /// when its server is there, SQLite otherwise), but the choice made in the
    /// first setup is respected from then on. The caller still validates the
    /// chosen storage against the bundle before starting.
    pub fn resolve_storage(&mut self, default: DbStorage) {
        if !self.storage_chosen {
            self.db_storage = default;
            self.storage_chosen = true;
        }
    }

    /// Writes the configuration, so it survives a restart.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }

        let mut out = String::from(
            "# InfoShop POS - counter configuration.\n\
             # Written by the launcher. Edit it by hand, or use \"Config\"\n\
             # in the tray menu.\n",
        );

        for (key, value) in self.env_pairs() {
            out.push_str(&format!("{key}={value}\n"));
        }

        out.push_str(&format!("POS_COUNTER_NAME={}\n", self.counter_name.clone().unwrap_or_default()));

        // Where the data lives: written on every save, so the mode of an
        // installation never changes by accident.
        out.push_str(&format!("DB_STORAGE={}\n", self.db_storage.as_str()));

        // The clock of the shop: the master and every counter have to agree, or
        // the same sale falls on different days in the reports.
        out.push_str(&format!("TIMEZONE={}\n", self.timezone));

        std::fs::write(path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// Writes the configuration of an installation that is back at the first setup.
    ///
    /// No `POS_MODE` line is written, so [`PosConfig::load`] reads the file as
    /// not chosen yet and the setup asks for the role and the database again.
    /// The timezone and the suggested database are kept.
    pub fn save_first_run(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }

        let out = format!(
            "# InfoShop POS - counter configuration.\n\
             # The setup has not been finished yet. Written by the launcher.\n\
             TIMEZONE={}\n\
             DB_STORAGE={}\n\
             POS_COUNTER_NAME=\n",
            self.timezone,
            self.db_storage.as_str()
        );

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
            (
                "POS_VERIFY_TLS".to_string(),
                if self.verify_tls { "true" } else { "false" }.to_string(),
            ),
        ]
    }

    /// Hands the certificate setting to the HTTP client, which every call to
    /// the master goes through.
    pub fn sync_tls_setting(&self) {
        crate::http::set_insecure_tls(!self.verify_tls);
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
        self.counter_name = None;
        self.http_port = None;
    }

    /// Forgets the whole installation so the first-run setup asks again.
    ///
    /// The role, the master connection and the database choice are cleared;
    /// the timezone stays as the suggested value. Calling [`choose_storage`]
    /// works again afterwards, so the database is not locked to the one
    /// picked the first time. The data files are not touched here.
    pub fn reset_installation(&mut self) {
        self.reset();
        self.mode = PosMode::Master;
        self.mode_chosen = false;
        self.storage_chosen = false;
        self.sync_interval_minutes = DEFAULT_SYNC_INTERVAL_MINUTES;
        self.verify_tls = true;
    }

    /// Takes everything a counter needs from a setup code.
    ///
    /// This only writes the fields; the caller checks the code with the
    /// master first (see [`apply_code`]).
    pub fn apply_setup_code(&mut self, code: &SetupCode) {
        self.mode = PosMode::Client;
        self.mode_chosen = true;
        self.master_url = Some(code.master_url.clone());
        self.client_token = Some(code.token.clone());
        self.client_id = Some(code.client_id.clone());
        self.register_no = code.register_no;
        self.store_id = code.store_id;
        self.counter_name = code.counter_name.clone();
    }

    /// Makes this installation the shop's server.
    ///
    /// The counters it used to be a counter of are forgotten: its token, its
    /// client id and its invoice series belong to the old master, not here.
    pub fn become_master(&mut self, port: u16) {
        self.reset();
        self.mode = PosMode::Master;
        self.mode_chosen = true;
        self.http_port = Some(port);
    }
}

/// Picks the database of a fresh installation during its first setup.
///
/// The choice is only offered before the role is chosen: switching an
/// installation that already has data is a database conversion, not a setup
/// option. MariaDB is only accepted when the bundle actually carries its
/// server.
pub fn choose_storage(
    config: &mut PosConfig,
    storage: DbStorage,
    mariadb_available: bool,
) -> Result<(), String> {
    if config.mode_chosen {
        return Err(
            "The database can only be chosen during the first setup. This installation is already set up."
                .to_string(),
        );
    }

    if storage == DbStorage::Mysql && !mariadb_available {
        return Err(
            "This package does not include MariaDB. Choose SQLite instead.".to_string(),
        );
    }

    config.db_storage = storage;
    config.storage_chosen = true;

    Ok(())
}

/// Writes only the database choice to `pos.conf`.
///
/// The first setup saves the database before the role is chosen, so this must
/// not write `POS_MODE`: a configuration with a mode in it counts as finished
/// and would skip the role choice on the next start.
pub fn save_storage_choice(path: &std::path::Path, storage: DbStorage) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }

    let contents = std::fs::read_to_string(path).unwrap_or_default();

    let mut lines: Vec<String> = contents
        .lines()
        .filter(|line| !line.trim_start().starts_with("DB_STORAGE="))
        .map(str::to_string)
        .collect();

    lines.push(format!("DB_STORAGE={}", storage.as_str()));

    std::fs::write(path, lines.join("\n") + "\n")
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The address of the master, without a trailing slash.
pub fn normalise_master_url(master_url: &str) -> Result<String, String> {
    let url = master_url.trim();

    if url.is_empty() {
        return Err("Give the address of the master.".into());
    }

    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("The address of the master must start with http:// or https://.".into());
    }

    Ok(url.trim_end_matches('/').to_string())
}

/// Is an InfoShop master at this address?
fn check_health(master_url: &str) -> Result<(), ConnectionReport> {
    match crate::http::get_json(&format!("{master_url}/api/sync/health")) {
        Ok(response) if response.status == 200 => Ok(()),
        Ok(response) => Err(ConnectionReport {
            ok: false,
            message: format!(
                "The master at {master_url} answered with status {}. That is not an InfoShop master.",
                response.status
            ),
        }),
        Err(message) => Err(ConnectionReport {
            ok: false,
            message: format!("Cannot reach the master at {master_url}: {message}"),
        }),
    }
}

/// Tests a master address that is not saved yet - the one typed in the setup
/// window.
///
/// Without a token it only answers whether a master is there at all. With a
/// token it answers the same question [`test_connection`] does: is the token
/// good for a counter of this master.
pub fn test_master(
    master_url: &str,
    token: Option<&str>,
    client_id: Option<&str>,
    insecure_tls: bool,
) -> ConnectionReport {
    let url = match normalise_master_url(master_url) {
        Ok(url) => url,
        Err(message) => return ConnectionReport { ok: false, message },
    };

    crate::http::set_insecure_tls(insecure_tls);

    let token = token.map(str::trim).filter(|token| !token.is_empty());

    if token.is_none() {
        return match check_health(&url) {
            Ok(()) => ConnectionReport {
                ok: true,
                message: format!("The master at {url} is reachable."),
            },
            Err(report) => report,
        };
    }

    let mut trial = PosConfig::default();
    trial.mode = PosMode::Client;
    trial.master_url = Some(url);
    trial.client_token = token.map(str::to_string);
    trial.client_id = client_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);

    test_connection(&trial)
}

/// Takes the connection from a setup code, after the master confirmed it.
///
/// The code is tried on a copy first: a code whose token the master does not
/// accept leaves the configuration as it was.
pub fn apply_code(config: &mut PosConfig, code: &SetupCode, insecure_tls: bool) -> Result<(), String> {
    let mut trial = config.clone();
    trial.apply_setup_code(code);

    let report = test_master(
        &code.master_url,
        Some(&code.token),
        Some(&code.client_id),
        insecure_tls,
    );

    if !report.ok {
        return Err(format!("The master did not accept this setup code: {}", report.message));
    }

    trial.verify_tls = !insecure_tls;
    *config = trial;

    Ok(())
}

/// Points an existing counter at another address of the same master.
///
/// The counter's own token is tried against the new address first. Only a
/// master that accepts the token is saved - the counter keeps its client id,
/// its token and its invoice series. A master that does not answer leaves the
/// configuration untouched: registering there would silently give the counter
/// a new invoice series.
pub fn keep_counter_at(
    config: &mut PosConfig,
    master_url: &str,
    insecure_tls: bool,
) -> Result<ConnectionReport, String> {
    let url = normalise_master_url(master_url)?;

    let has_token = config
        .client_token
        .as_deref()
        .map(str::trim)
        .map(|token| !token.is_empty())
        .unwrap_or(false);

    if config.mode != PosMode::Client || !has_token || config.client_id.is_none() {
        return Err("This computer is not a counter yet - connect it to its master first.".into());
    }

    let report = test_master(&url, config.client_token.as_deref(), config.client_id.as_deref(), insecure_tls);

    if !report.ok {
        return Err(format!(
            "{} Paste the setup code the shop gave you, or let the master allocate a new counter - that will change your invoice numbers.",
            report.message
        ));
    }

    config.master_url = Some(url);
    config.verify_tls = !insecure_tls;

    Ok(report)
}

/// What the master said when the counter asked whether it can talk to it.
#[derive(Clone, serde::Serialize)]
#[derive(Debug)]
pub struct ConnectionReport {
    /// Did the counter get a clean "yes"?
    pub ok: bool,
    /// The sentence to show the user.
    pub message: String,
}

/// Asks the master whether this counter can talk to it.
///
/// The question has two parts: is the master there, and is this token the
/// right one for this counter. Each has its own answer, because "cannot reach"
/// and "the token belongs to another counter" need very different repairs.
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
                message: "This counter has no master yet - give the address of the master first.".to_string(),
            }
        }
    };

    // Is the master there at all?
    if let Err(report) = check_health(&master_url) {
        return report;
    }

    // Is the token good, and is it this counter's token?
    let token = match config.client_token.as_deref().map(str::trim) {
        Some(token) if !token.is_empty() => token.to_string(),
        _ => {
            return ConnectionReport {
                ok: false,
                message: "This counter has no token yet.".to_string(),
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
                .unwrap_or_else(|| "the counter".to_string());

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
                .unwrap_or_else(|| "The token belongs to another counter.".to_string()),
        },
        404 => ConnectionReport {
            ok: false,
            message: format!(
                "The master at {master_url} has no sync API - it is an older master without counters."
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

/// Reads a setting that is written as "on"/"off".
fn is_off(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "no" | "off"
    )
}

/// Where the data of an installation that never chose lives.
///
/// The configuration sits in the data directory of the installation, so the
/// directory itself answers: a MariaDB data directory beside it means this is
/// a MariaDB installation.
fn storage_from_data_dir(path: &Path) -> DbStorage {
    let has_mariadb_data = path
        .parent()
        .map(|dir| dir.join("mysql").exists())
        .unwrap_or(false);

    if has_mariadb_data {
        DbStorage::Mysql
    } else {
        DbStorage::Sqlite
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
        config.counter_name = Some("Counter 1".to_string());
        config.save(&path).expect("the configuration should be written");

        let loaded = PosConfig::load(&path);

        assert_eq!(loaded.mode, PosMode::Client);
        assert_eq!(loaded.master_url.as_deref(), Some("http://192.168.1.10:8080"));
        assert_eq!(loaded.client_token.as_deref(), Some("1|secret"));
        assert_eq!(loaded.client_id.as_deref(), Some("abc-123"));
        assert_eq!(loaded.store_id, Some(2));
        assert_eq!(loaded.register_no, Some(7));
        assert_eq!(loaded.counter_name.as_deref(), Some("Counter 1"));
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
        config.register_no = Some(7);
        config.store_id = Some(2);
        config.counter_name = Some("Counter 1".to_string());
        config.http_port = Some(8080);

        config.reset();

        assert_eq!(config.mode, PosMode::Master);
        assert!(config.master_url.is_none());
        assert!(config.client_token.is_none());
        assert!(config.client_id.is_none());
        assert!(config.register_no.is_none());
        assert!(config.store_id.is_none());
        assert!(config.counter_name.is_none());
        assert!(config.http_port.is_none());
    }

    #[test]
    fn becoming_the_master_clears_the_counter_fields() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some("https://shop.example.com".to_string());
        config.client_token = Some("1|secret".to_string());
        config.client_id = Some("abc-123".to_string());
        config.register_no = Some(7);
        config.store_id = Some(2);
        config.counter_name = Some("Counter 1".to_string());

        config.become_master(8080);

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
    fn a_setup_code_fills_the_counter_fields() {
        let code = crate::setupcode::parse(
            "infoshop://setup?m=https%3A%2F%2Fshop.example.com&c=abc-123&t=1%7Csecret&r=2&s=1&n=Counter+1",
        )
        .unwrap();

        let mut config = PosConfig::default();
        config.apply_setup_code(&code);

        assert_eq!(config.mode, PosMode::Client);
        assert!(config.mode_chosen);
        assert_eq!(config.master_url.as_deref(), Some("https://shop.example.com"));
        assert_eq!(config.client_token.as_deref(), Some("1|secret"));
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
        assert_eq!(config.register_no, Some(2));
        assert_eq!(config.store_id, Some(1));
        assert_eq!(config.counter_name.as_deref(), Some("Counter 1"));
        assert!(config.is_ready());
    }

    #[test]
    fn testing_a_master_address_asks_the_master_it_is_given() {
        let master = mock_master();

        let report = test_master(&master, None, None, false);

        assert!(report.ok, "the report says: {}", report.message);
        assert!(report.message.contains(&master), "the report says: {}", report.message);
        assert!(report.message.contains("reachable"), "the report says: {}", report.message);
    }

    #[test]
    fn testing_a_master_with_a_token_verifies_the_token_there() {
        let master = mock_master();

        let good = test_master(&master, Some("good"), Some("abc-123"), false);
        assert!(good.ok, "the report says: {}", good.message);
        assert!(good.message.contains("Ada"), "the report says: {}", good.message);

        let wrong = test_master(&master, Some("other"), Some("abc-123"), false);
        assert!(!wrong.ok);
        assert!(wrong.message.contains("another counter"), "the report says: {}", wrong.message);
    }

    #[test]
    fn testing_an_address_without_a_master_reports_the_scratch_url() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        drop(listener);

        let report = test_master(&closed, Some("good"), Some("abc-123"), false);

        assert!(!report.ok);
        assert!(report.message.contains(&closed), "the report says: {}", report.message);
    }

    #[test]
    fn testing_an_address_without_a_scheme_is_refused() {
        let report = test_master("192.168.1.10:8080", None, None, false);

        assert!(!report.ok);
        assert!(report.message.contains("http://"));
    }

    #[test]
    fn a_setup_code_is_only_applied_when_the_master_accepts_its_token() {
        let master = mock_master();
        let code = crate::setupcode::SetupCode {
            master_url: master.clone(),
            client_id: "abc-123".to_string(),
            token: "good".to_string(),
            register_no: Some(2),
            store_id: Some(1),
            counter_name: Some("Counter 1".to_string()),
        };

        let mut config = PosConfig::default();
        apply_code(&mut config, &code, false).expect("the master accepts the token");

        assert_eq!(config.mode, PosMode::Client);
        assert!(config.mode_chosen);
        assert_eq!(config.master_url.as_deref(), Some(master.as_str()));
        assert_eq!(config.client_token.as_deref(), Some("good"));
        assert_eq!(config.register_no, Some(2));

        // A code whose token the master refuses leaves the configuration alone.
        let mut refused = PosConfig::default();
        let mut bad = code.clone();
        bad.token = "other".to_string();

        let error = apply_code(&mut refused, &bad, false).expect_err("the master refuses the token");

        assert!(error.contains("setup code"), "the error says: {error}");
        assert_eq!(refused.mode, PosMode::Master);
        assert!(!refused.mode_chosen);
        assert!(refused.client_token.is_none());
    }

    #[test]
    fn re_pointing_a_counter_keeps_its_identity_when_the_master_answers() {
        let master = mock_master();
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.mode_chosen = true;
        config.master_url = Some("http://old.example.com".to_string());
        config.client_token = Some("good".to_string());
        config.client_id = Some("abc-123".to_string());
        config.register_no = Some(2);
        config.store_id = Some(1);
        config.counter_name = Some("Counter 1".to_string());

        let report = keep_counter_at(&mut config, &master, false)
            .expect("the master at the new address knows this counter");

        assert!(report.ok);
        assert_eq!(config.master_url.as_deref(), Some(master.as_str()));
        assert_eq!(config.client_token.as_deref(), Some("good"));
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
        assert_eq!(config.register_no, Some(2));
    }

    #[test]
    fn re_pointing_a_counter_leaves_it_alone_when_the_master_refuses_it() {
        let master = mock_master();
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.mode_chosen = true;
        config.master_url = Some("http://old.example.com".to_string());
        config.client_token = Some("other".to_string());
        config.client_id = Some("abc-123".to_string());
        config.register_no = Some(2);

        let error = keep_counter_at(&mut config, &master, false)
            .expect_err("the master at the new address does not know this counter");

        assert!(error.contains("setup code"), "the error says: {error}");
        assert_eq!(config.master_url.as_deref(), Some("http://old.example.com"));
        assert_eq!(config.client_token.as_deref(), Some("other"));
        assert_eq!(config.client_id.as_deref(), Some("abc-123"));
        assert_eq!(config.register_no, Some(2));
    }

    #[test]
    fn re_pointing_an_installation_that_is_not_a_counter_is_refused() {
        let mut config = PosConfig::default();

        let error = keep_counter_at(&mut config, "http://192.168.1.10:8080", false)
            .expect_err("a master is not a counter");

        assert!(error.contains("not a counter"), "the error says: {error}");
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
    fn a_fresh_installation_with_a_mariadb_directory_uses_mariadb() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-fresh-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mysql")).expect("cannot create the test directory");

        let config = PosConfig::load(&dir.join("pos.conf"));

        assert_eq!(config.db_storage, DbStorage::Mysql);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_bundle_decides_where_the_data_lives_when_nothing_was_chosen() {
        let mut config = PosConfig::default();

        assert!(!config.storage_chosen);

        // Nothing was chosen yet, so the bundle's storage applies.
        config.resolve_storage(DbStorage::Mysql);

        assert_eq!(config.db_storage, DbStorage::Mysql);
        assert!(config.storage_chosen);
    }

    #[test]
    fn a_chosen_sqlite_database_is_kept_in_a_mariadb_bundle() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-sqlite-choice-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mysql")).expect("cannot create the test directory");
        let path = dir.join("pos.conf");

        let mut config = PosConfig::default();
        config.mode_chosen = false;
        choose_storage(&mut config, DbStorage::Sqlite, true)
            .expect("sqlite is always available");
        config.save(&path).expect("the configuration should be written");

        let mut loaded = PosConfig::load(&path);
        loaded.resolve_storage(DbStorage::Mysql);

        assert_eq!(loaded.db_storage, DbStorage::Sqlite);
        assert!(loaded.storage_chosen);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn maria_db_cannot_be_chosen_from_a_sqlite_only_package() {
        let mut config = PosConfig::default();

        let error = choose_storage(&mut config, DbStorage::Mysql, false)
            .expect_err("MariaDB is not in this package");

        assert!(error.contains("MariaDB"), "the error says: {error}");
        assert_eq!(config.db_storage, DbStorage::Sqlite);
    }

    #[test]
    fn saving_only_the_storage_does_not_finish_the_setup() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-storage-choice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the test directory");
        let path = dir.join("pos.conf");

        let mut config = PosConfig::default();
        choose_storage(&mut config, DbStorage::Sqlite, true).expect("sqlite is available");
        save_storage_choice(&path, config.db_storage).expect("the choice should be written");

        let loaded = PosConfig::load(&path);

        assert!(!loaded.mode_chosen, "the role has not been chosen yet");
        assert_eq!(loaded.db_storage, DbStorage::Sqlite);
        assert!(loaded.storage_chosen);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_database_cannot_be_changed_after_the_first_setup() {
        let mut config = PosConfig::default();
        config.become_master(8080);

        let error = choose_storage(&mut config, DbStorage::Sqlite, true)
            .expect_err("an installation with a role is already set up");

        assert!(error.contains("first setup"), "the error says: {error}");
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
    fn a_counter_without_a_master_is_not_connected() {
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;

        let report = test_connection(&config);

        assert!(!report.ok);
        assert!(report.message.contains("no master"));
    }

    #[test]
    fn a_counter_asks_the_master_whether_it_may_sync() {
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
    fn a_counter_that_borrows_the_token_of_another_counter_is_refused() {
        let master = mock_master();
        let mut config = PosConfig::default();
        config.mode = PosMode::Client;
        config.master_url = Some(master.clone());
        config.client_token = Some("other".to_string());
        config.client_id = Some("abc-123".to_string());

        let report = test_connection(&config);

        assert!(!report.ok);
        assert!(report.message.contains("another counter"), "the report says: {}", report.message);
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
                        "{\"status\":\"error\",\"message\":\"This token belongs to another counter.\"}"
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

    #[test]
    fn resetting_the_installation_lets_the_database_be_chosen_again() {
        let mut config = PosConfig::default();
        config.timezone = "Asia/Colombo".to_string();
        choose_storage(&mut config, DbStorage::Sqlite, true).expect("sqlite is available");
        config.become_master(8080);

        config.reset_installation();

        assert!(!config.mode_chosen, "the role has to be chosen again");
        assert!(!config.storage_chosen, "the database has to be chosen again");
        assert_eq!(config.timezone, "Asia/Colombo", "the timezone stays as the suggestion");
        assert!(config.master_url.is_none());
        assert!(config.client_token.is_none());

        choose_storage(&mut config, DbStorage::Mysql, true)
            .expect("the database is not locked after a reset");
        assert_eq!(config.db_storage, DbStorage::Mysql);
    }

    #[test]
    fn a_reset_installation_loads_as_unchosen_with_its_timezone() {
        let dir = std::env::temp_dir().join(format!("infoshop-pos-reset-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("cannot create the test directory");
        let path = dir.join("pos.conf");

        let mut config = PosConfig::default();
        config.timezone = "Asia/Colombo".to_string();
        config.become_master(8080);
        config.db_storage = DbStorage::Sqlite;
        config.reset_installation();
        config.save_first_run(&path).expect("the configuration should be written");

        let mut loaded = PosConfig::load(&path);

        assert!(!loaded.mode_chosen, "the first-run setup must open again");
        assert_eq!(loaded.timezone, "Asia/Colombo");
        assert_eq!(loaded.db_storage, DbStorage::Sqlite);
        assert!(
            choose_storage(&mut loaded, DbStorage::Mysql, true).is_ok(),
            "the database has to be selectable again after a reset"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
