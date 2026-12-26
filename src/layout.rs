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
}

impl Layout {
    pub fn resolve(root_override: Option<PathBuf>) -> Result<Self, String> {
        let root = match root_override {
            Some(p) => p,
            None => std::env::current_exe()
                .map_err(|e| format!("cannot locate launcher executable: {e}"))?
                .parent()
                .ok_or("cannot determine launcher directory")?
                .to_path_buf(),
        };
        let root = root.canonicalize().unwrap_or(root);

        Ok(Self {
            php_exe: root.join("php").join("php.exe"),
            mariadb_bin: root.join("mariadb").join("bin"),
            app_dir: root.join("app"),
            data_dir: root.join("data"),
            datadir: root.join("data").join("mysql"),
            logs_dir: root.join("data").join("logs"),
            env_template: root.join("launcher.env"),
            my_ini: root.join("data").join("my.ini"),
            root,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        for (path, label) in [
            (&self.php_exe, "php/php.exe"),
            (&self.mariadb_bin.join("mysqld.exe"), "mariadb/bin/mysqld.exe"),
            (&self.app_dir.join("artisan"), "app/artisan"),
            (&self.datadir, "data/mysql (database)"),
            (&self.env_template, "launcher.env"),
        ] {
            if !path.exists() {
                return Err(format!(
                    "{label} not found at {}\n\nThe bundle looks incomplete - re-extract the full zip.",
                    path.display()
                ));
            }
        }
        Ok(())
    }
}
