//! Filesystem layout of a launcher bundle.
//!
//! ```text
//! infoshop-pos/
//! ├── infoshop-pos.exe
//! ├── launcher.env        # .env template (ports substituted at runtime)
//! ├── php/                # portable PHP
//! ├── mariadb/            # portable MariaDB
//! ├── app/                # Laravel application (router.php included)
//! └── data/               # runtime state: mysql/, my.ini, logs/
//! ```

use std::path::PathBuf;

pub const DB_NAME: &str = "infoshop";
pub const DB_USER: &str = "infoshop";
pub const DB_PASS: &str = "infoshop-app";
pub const DB_ROOT_PASS: &str = "infoshop-root";

pub const MUTEX_NAME: &str = "Local\\InfoShopLauncherInstance";

#[derive(Clone)]
pub struct Layout {
    pub root: PathBuf,
    pub php_exe: PathBuf,
    pub mariadb_bin: PathBuf,
    pub app_dir: PathBuf,
    pub data_dir: PathBuf,
    pub datadir: PathBuf,
    pub logs_dir: PathBuf,
    pub env_template: PathBuf,
    pub my_ini: PathBuf,
    /// The SQLite database of this installation.
    pub sqlite_path: PathBuf,
    /// Development mode: running straight from `target/release` against the
    /// repo's `resources/` runtimes and the `infoshop` source tree.
    pub dev_mode: bool,
}

impl Layout {
    pub fn resolve(root_override: Option<PathBuf>) -> Result<Self, String> {
        if let Some(root) = root_override {
            return Ok(Self::bundle(root));
        }

        let exe_dir = std::env::current_exe()
            .map_err(|e| format!("cannot locate launcher executable: {e}"))?
            .parent()
            .ok_or("cannot determine launcher directory")?
            .to_path_buf();

        // Bundle layout: php/ and mariadb/ sit next to the executable.
        if exe_dir.join("php").join("php.exe").exists() {
            return Ok(Self::bundle(exe_dir));
        }

        // Development layout: target/release/infoshop-launcher.exe.
        if let Some(project) = exe_dir.parent().and_then(|p| p.parent()) {
            if project.join("resources").join("php").join("php.exe").exists() {
                let app = project
                    .parent()
                    .map(|repo| repo.join("infoshop"))
                    .unwrap_or_else(|| project.join("infoshop"));
                return Ok(Self {
                    root: project.to_path_buf(),
                    php_exe: project.join("resources").join("php").join("php.exe"),
                    mariadb_bin: project.join("resources").join("mariadb").join("bin"),
                    app_dir: app,
                    data_dir: project.join("data"),
                    datadir: project.join("data").join("mysql"),
                    logs_dir: project.join("data").join("logs"),
                    env_template: project.join("launcher.env"),
                    my_ini: project.join("data").join("my.ini"),
                    sqlite_path: project.join("data").join("infoshop.sqlite"),
                    dev_mode: true,
                });
            }
        }

        Ok(Self::bundle(exe_dir))
    }

    fn bundle(root: PathBuf) -> Self {
        let root = strip_verbatim_prefix(root.canonicalize().unwrap_or(root));
        Self {
            php_exe: root.join("php").join("php.exe"),
            mariadb_bin: root.join("mariadb").join("bin"),
            app_dir: root.join("app"),
            data_dir: root.join("data"),
            datadir: root.join("data").join("mysql"),
            logs_dir: root.join("data").join("logs"),
            env_template: root.join("launcher.env"),
            my_ini: root.join("data").join("my.ini"),
            sqlite_path: root.join("data").join("infoshop.sqlite"),
            root,
            dev_mode: false,
        }
    }

    /// Router script argument for `php -S`. Bundles ship `app/router.php`;
    /// the dev tree uses `scripts/router.php` from the launcher project.
    pub fn router_arg(&self) -> String {
        if self.app_dir.join("router.php").exists() {
            "router.php".to_string()
        } else {
            self.root
                .join("scripts")
                .join("router.php")
                .to_string_lossy()
                .into_owned()
        }
    }

    /// The counter configuration: master or client, and the master it talks to.
    pub fn pos_config_path(&self) -> PathBuf {
        self.data_dir.join("pos.conf")
    }

    /// Is the portable MariaDB of this installation there?
    ///
    /// MariaDB is not bundled with the SQLite package; it is downloaded when
    /// a shop switches to MariaDB mode.
    pub fn mariadb_available(&self) -> bool {
        self.mariadb_bin.join("mysqld.exe").exists()
    }

    /// Where the data of this installation lives, when it has not chosen yet.
    ///
    /// The bundle decides: a bundle that carries MariaDB is a MariaDB
    /// installation, a bundle without it keeps its data in a SQLite file. A
    /// fresh installation therefore never has to ask, and it never ends up
    /// with a MariaDB server that was never started.
    pub fn default_storage(&self) -> crate::pos::DbStorage {
        if self.mariadb_available() {
            crate::pos::DbStorage::Mysql
        } else {
            crate::pos::DbStorage::Sqlite
        }
    }

    /// Checks the bundle for the parts the storage mode needs.
    pub fn validate(&self, storage: crate::pos::DbStorage) -> Result<(), String> {
        let mut missing: Vec<&str> = Vec::new();
        for (path, label) in [
            (&self.php_exe, "php/php.exe"),
            (&self.app_dir.join("artisan"), "app/artisan"),
            (&self.env_template, "launcher.env"),
        ] {
            if !path.exists() {
                missing.push(label);
            }
        }

        match storage {
            crate::pos::DbStorage::Mysql => {
                if !self.mariadb_bin.join("mysqld.exe").exists() {
                    missing.push("mariadb/bin/mysqld.exe");
                }

                // The data directory is not required up front: a bundle that
                // erased its database on reset (or a development checkout)
                // creates and initialises it on the next start.
            }
            crate::pos::DbStorage::Sqlite => {
                // The file itself is created on the fly; only the directory
                // that holds it has to be writable.
                if let Err(e) = std::fs::create_dir_all(&self.data_dir) {
                    return Err(format!("cannot create {}: {e}", self.data_dir.display()));
                }
            }
        }

        if !missing.is_empty() {
            return Err(format!(
                "missing from the bundle: {}\n\nThe bundle looks incomplete - re-extract the full zip.",
                missing.join(", ")
            ));
        }
        Ok(())
    }
}

/// Windows canonicalize() returns an extended-length path (`\\?\C:\...`).
///
/// PHP's file checks do not accept that prefix, so the generated SQLite path
/// looks missing to Laravel even after the launcher created the file. Keep a
/// normal absolute path instead; UNC paths keep their `\\server\share` form.
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();

    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }

    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }

    path
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim_prefix;
    use std::path::PathBuf;

    #[test]
    fn verbatim_windows_prefix_is_removed() {
        let path = PathBuf::from(r"\\?\C:\shop\data\infoshop.sqlite");

        assert_eq!(
            strip_verbatim_prefix(path),
            PathBuf::from(r"C:\shop\data\infoshop.sqlite")
        );
    }

    #[test]
    fn unc_verbatim_prefix_becomes_a_normal_unc_path() {
        let path = PathBuf::from(r"\\?\UNC\server\share\data\infoshop.sqlite");

        assert_eq!(
            strip_verbatim_prefix(path),
            PathBuf::from(r"\\server\share\data\infoshop.sqlite")
        );
    }
}
