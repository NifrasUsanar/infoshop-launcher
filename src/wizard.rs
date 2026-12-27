//! The first-run wizard: is this the shop's own server, or a till?
//!
//! A fresh installation has not chosen yet. The wizard asks, and writes the
//! answer into `data/pos.conf`. A till registers itself with its master
//! right there, so the shop owner only has to type the address of the master
//! and the account they have there.

use crate::pos::{PosConfig, PosMode, MASTER_HTTP_PORT};
use crate::registration;
use crate::util;
use crate::window;
use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// What the wizard shows when it opens.
#[derive(Serialize)]
pub struct WizardInfo {
    /// Has this installation already chosen?
    pub chosen: bool,
    /// The address the other machines of the shop can reach this one at.
    pub lan_address: String,
    /// The port this installation serves on.
    pub port: u16,
    /// The master this till knows, if it knows one.
    pub master_url: String,
    /// The name of this till.
    pub till_name: String,
}

/// What a till learns when it registers itself.
#[derive(Serialize)]
pub struct Connected {
    pub master_url: String,
    pub till_name: String,
    pub client_id: String,
    pub token: String,
    pub store_id: u64,
    pub store_name: String,
    pub register_no: u64,
}

/// Opens (or shows) the wizard window.
pub fn open(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("wizard") {
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    util::log("the setup wizard is opening");

    let _ = WebviewWindowBuilder::new(app, "wizard", WebviewUrl::App("wizard.html".into()))
        .title("InfoShop POS - setup")
        .inner_size(640.0, 700.0)
        .resizable(false)
        .center()
        .build();
}

/// The information the wizard needs.
#[tauri::command]
pub fn wizard_info(app: AppHandle) -> Result<WizardInfo, String> {
    let path = window::config_path(&app)?;
    let config = PosConfig::load(&path);

    let port = window::serving_port(&app).unwrap_or(config.http_port.unwrap_or(MASTER_HTTP_PORT));

    Ok(WizardInfo {
        chosen: config.mode_chosen,
        lan_address: util::lan_address(port),
        port,
        master_url: config.master_url.clone().unwrap_or_default(),
        till_name: config.till_name.clone().unwrap_or_default(),
    })
}

/// This installation is the master: it holds the data of the shop.
#[tauri::command]
pub fn wizard_finish_master(app: AppHandle) -> Result<WizardInfo, String> {
    let path = window::config_path(&app)?;
    let mut config = PosConfig::load(&path);

    config.mode = PosMode::Master;
    config.mode_chosen = true;
    config.http_port = window::serving_port(&app);

    config.save(&path)?;

    util::log("the wizard: this installation is the master");

    wizard_info(app)
}

/// This installation is a till: it registers itself with its master.
#[tauri::command]
pub async fn wizard_connect(
    app: AppHandle,
    master_url: String,
    till_name: String,
    email: String,
    password: String,
) -> Result<Connected, String> {
    let path = window::config_path(&app)?;

    tauri::async_runtime::spawn_blocking(move || {
        let mut config = PosConfig::load(&path);

        // A till that already knows its id keeps it, so its invoice numbers
        // survive a reinstall.
        let known = config.client_id.clone();

        let registered = registration::register(
            &master_url,
            &till_name,
            &email,
            &password,
            known.as_deref(),
        )?;

        registration::apply(&mut config, &master_url, &registered, &till_name);
        config.mode_chosen = true;
        config.save(&path)?;

        util::log(&format!(
            "the wizard: till \"{}\" registered at {} as {} in {}",
            till_name, master_url, registered.client_id, registered.store_name
        ));

        Ok::<Connected, String>(Connected {
            master_url: config.master_url.clone().unwrap_or_default(),
            till_name: till_name.trim().to_string(),
            client_id: registered.client_id,
            token: registered.token,
            store_id: registered.store_id,
            store_name: registered.store_name,
            register_no: registered.register_no,
        })
    })
    .await
    .map_err(|e| format!("The wizard failed: {e}"))?
}
