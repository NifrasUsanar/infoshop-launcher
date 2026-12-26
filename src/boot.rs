//! The startup sequence shared by both front-ends (native window / browser).
//!
//! Resolves the bundle layout, prepares the runtime files, starts MariaDB and
//! PHP and returns the running servers plus the URL of the application.

use crate::layout::Layout;
use crate::servers::Servers;
use crate::util;
use crate::{bootstrap, envfile, storage};

pub struct Boot {
    pub layout: Layout,
    pub servers: Servers,
    pub url: String,
}

pub fn start(root: Option<std::path::PathBuf>) -> Result<Boot, String> {
    let layout = Layout::resolve(root)?;

    std::fs::create_dir_all(&layout.logs_dir)
        .map_err(|e| format!("cannot create {}: {e}", layout.logs_dir.display()))?;
    util::init_log(&layout.logs_dir.join("launcher.log"));
    util::log("launcher starting");

    layout.validate()?;

    // public/storage -> storage/app/public (Laravel uploads). The bundle cannot
    // ship a junction, so make sure it exists before the app is served.
    if !layout.dev_mode {
        if let Err(message) = storage::ensure_public_storage_link(&layout.app_dir) {
            util::log(&format!("WARNING: cannot create public/storage link: {message}"));
        }
    }

    let db_port = util::free_port()?;
    let http_port = util::free_port()?;

    envfile::write_my_ini(&layout, db_port)?;
    envfile::write_env(&layout, db_port, http_port)?;

    // Never serve a Vite dev-server pointer; the bundle ships built assets.
    bootstrap::ensure_built_assets(&layout);

    if layout.dev_mode {
        bootstrap::init_datadir(&layout)?;
    }

    let servers = Servers::start(&layout, db_port, http_port)?;

    if layout.dev_mode {
        bootstrap::ensure_database(&layout, db_port, http_port)?;
    }

    let url = format!("http://127.0.0.1:{http_port}");
    Ok(Boot {
        layout,
        servers,
        url,
    })
}
