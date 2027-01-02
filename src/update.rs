//! GitHub release check and self-update for the launcher bundle.
//!
//! The Laravel app updates from Maintenance -> System Update with a compact
//! app-core ZIP. The launcher itself is a bundled runtime (launcher exe +
//! PHP + MariaDB + app baseline), so its update downloads the full launcher
//! bundle from GitHub Releases and swaps the runtime files around the user's
//! existing data folder and app uploads.

use crate::layout::Layout;
use crate::util;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MANIFEST_URL: &str =
    "https://github.com/NifrasUsanar/InfoShop/releases/latest/download/version.json";
const ALLOWED_DOWNLOAD_PREFIX: &str =
    "https://github.com/NifrasUsanar/InfoShop/releases/download/";
const MAX_DOWNLOAD_BYTES: u64 = 350 * 1024 * 1024;

#[derive(Deserialize, Debug, Clone)]
struct Manifest {
    #[serde(default)]
    version: String,
    #[serde(default)]
    released_at: String,
    #[serde(default)]
    launcher: Option<ManifestAsset>,
}

#[derive(Deserialize, Serialize, Debug, Clone, Default)]
struct ManifestAsset {
    #[serde(default)]
    version: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size: u64,
}

#[derive(Serialize, Debug, Clone)]
pub struct LauncherUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub published: bool,
    pub update_available: bool,
    pub can_install: bool,
    pub blocked_reason: Option<String>,
    pub download_url: String,
    pub sha256: String,
    pub size: u64,
    pub released_at: String,
    pub app_version: String,
}

pub struct PreparedLauncherUpdate {
    pub script_path: PathBuf,
    pub root: PathBuf,
    pub version: String,
    pub app_updated: bool,
}

/// The version of the Laravel app currently installed in the bundle.
pub fn installed_app_version(layout: &Layout) -> String {
    read_config_value(&layout.app_dir.join("config").join("version.php"), "version")
        .or_else(|| read_app_version_json(&layout.app_dir))
        .unwrap_or_else(|| "0.0.0".to_string())
}

/// The version of this launcher binary.
pub fn installed_launcher_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn read_config_value(path: &Path, key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let needle = format!("'{key}'");
    let start = text.find(&needle)? + needle.len();
    let rest = &text[start..];
    let arrow = rest.find("=>")?;
    let rest = &rest[arrow + 2..];
    let quote = rest.find('\'')?;
    let after = &rest[quote + 1..];
    let end = after.find('\'')?;
    let value = after[..end].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn read_app_version_json(app_dir: &Path) -> Option<String> {
    let text = fs::read_to_string(app_dir.join("version.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    json.get("app_version")
        .or_else(|| json.get("version"))
        .and_then(|value| value.as_str())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn app_version_in_dir(app_dir: &Path) -> String {
    read_config_value(&app_dir.join("config").join("version.php"), "version")
        .or_else(|| read_app_version_json(app_dir))
        .unwrap_or_else(|| "0.0.0".to_string())
}

/// Compares dotted versions numerically (`1.10.0` is newer than `1.9.9`).
pub(crate) fn is_newer(remote: &str, current: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .trim()
            .trim_start_matches('v')
            .split(|c: char| c == '.' || c == '-' || c == '+' || c == ' ')
            .map(|part| {
                part.chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };

    let remote_parts = parse(remote);
    let current_parts = parse(current);
    let count = remote_parts.len().max(current_parts.len());

    for index in 0..count {
        let left = remote_parts.get(index).copied().unwrap_or(0);
        let right = current_parts.get(index).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }

    false
}

fn fetch_manifest() -> Result<Manifest, String> {
    let response = crate::http::get_json(MANIFEST_URL)?;

    if response.status != 200 {
        return Err(format!(
            "GitHub answered with status {} while checking for updates.",
            response.status
        ));
    }

    serde_json::from_str::<Manifest>(&response.body)
        .map_err(|error| format!("The GitHub update manifest could not be read: {error}"))
}

/// Checks the shared GitHub release manifest for a newer launcher bundle.
pub fn check_launcher_update(layout: &Layout) -> Result<LauncherUpdateInfo, String> {
    let manifest = fetch_manifest()?;
    let current = installed_launcher_version();
    let app_version = installed_app_version(layout);

    let Some(asset) = manifest.launcher else {
        return Ok(LauncherUpdateInfo {
            current_version: current.clone(),
            latest_version: current,
            published: false,
            update_available: false,
            can_install: false,
            blocked_reason: Some(
                "The latest GitHub release does not publish a launcher package.".to_string(),
            ),
            download_url: String::new(),
            sha256: String::new(),
            size: 0,
            released_at: manifest.released_at,
            app_version,
        });
    };

    let latest = if asset.version.trim().is_empty() {
        manifest.version.clone()
    } else {
        asset.version.trim().to_string()
    };
    let update_available = is_newer(&latest, &current);
    let mut blocked_reason: Option<String> = None;

    if update_available {
        if layout.dev_mode {
            blocked_reason = Some(
                "Launcher updates are disabled while the launcher runs from the development tree."
                    .to_string(),
            );
        } else if !asset.url.starts_with(ALLOWED_DOWNLOAD_PREFIX) {
            blocked_reason = Some(
                "The launcher download URL is not from the configured GitHub repository."
                    .to_string(),
            );
        } else if asset.sha256.trim().is_empty() || asset.sha256.trim().len() != 64 {
            blocked_reason = Some(
                "The release manifest does not include a SHA-256 checksum for the launcher package."
                    .to_string(),
            );
        } else if asset.size > MAX_DOWNLOAD_BYTES {
            blocked_reason = Some("The launcher package is larger than the allowed limit.".to_string());
        }
    }

    Ok(LauncherUpdateInfo {
        current_version: current,
        latest_version: latest,
        published: true,
        update_available,
        can_install: update_available && blocked_reason.is_none(),
        blocked_reason,
        download_url: asset.url,
        sha256: asset.sha256.trim().to_ascii_lowercase(),
        size: asset.size,
        released_at: manifest.released_at,
        app_version,
    })
}

/// Downloads, verifies and stages a launcher bundle update, then writes the
/// helper script that swaps the files after this process exits.
pub fn prepare_launcher_update(layout: &Layout) -> Result<PreparedLauncherUpdate, String> {
    let info = check_launcher_update(layout)?;

    if !info.published {
        return Err(info.blocked_reason.unwrap_or_else(|| {
            "The latest GitHub release does not publish a launcher package.".to_string()
        }));
    }

    if !info.update_available {
        return Err(format!(
            "The launcher is already up to date (version {}).",
            info.current_version
        ));
    }

    if !info.can_install {
        return Err(info
            .blocked_reason
            .unwrap_or_else(|| "This launcher update cannot be installed automatically.".to_string()));
    }

    let stamp = format!(
        "{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        std::process::id()
    );

    let updates_dir = layout.data_dir.join("updates");
    fs::create_dir_all(&updates_dir)
        .map_err(|e| format!("cannot create {}: {e}", updates_dir.display()))?;

    let staging_dir = updates_dir.join(format!("launcher-{}", info.latest_version));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("cannot create {}: {e}", staging_dir.display()))?;

    let zip_path = staging_dir.join("bundle.zip");

    util::log(&format!(
        "launcher update: downloading {} ({})",
        info.latest_version, info.download_url
    ));

    let downloaded = crate::http::download_file(&info.download_url, &zip_path, MAX_DOWNLOAD_BYTES)
        .map_err(|e| {
            let _ = fs::remove_dir_all(&staging_dir);
            format!("The launcher update could not be downloaded: {e}")
        })?;

    if info.size > 0 && downloaded != info.size {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(format!(
            "The downloaded launcher package size does not match the manifest (expected {} bytes, received {}).",
            info.size, downloaded
        ));
    }

    let actual_hash = sha256_file(&zip_path).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        format!("The launcher package could not be verified: {e}")
    })?;

    if !actual_hash.eq_ignore_ascii_case(info.sha256.trim()) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err("The downloaded launcher package failed the SHA-256 checksum check.".to_string());
    }

    let extract_dir = staging_dir.join("extracted");
    fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("cannot create {}: {e}", extract_dir.display()))?;

    validate_zip_entries(&zip_path).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        e
    })?;
    extract_zip(&zip_path, &extract_dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        e
    })?;
    let _ = fs::remove_file(&zip_path);

    let bundle_root = resolve_bundle_root(&extract_dir);
    validate_bundle_root(&bundle_root).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        e
    })?;

    let installed_app = installed_app_version(layout);
    let staged_app = app_version_in_dir(&bundle_root.join("app"));
    let app_updated = is_newer(&staged_app, &installed_app);
    let preserve_app = !app_updated;

    util::log(&format!(
        "launcher update: installed app {}, bundled app {} ({})",
        installed_app,
        staged_app,
        if app_updated {
            "will update app files"
        } else {
            "keeping installed app"
        }
    ));

    let script_path = updates_dir.join(format!("install-launcher-{stamp}.ps1"));
    let script = build_install_script(
        &layout.root,
        &bundle_root,
        std::process::id(),
        &stamp,
        preserve_app,
        app_updated,
    );
    fs::write(&script_path, script)
        .map_err(|e| format!("cannot write the update helper script: {e}"))?;

    Ok(PreparedLauncherUpdate {
        script_path,
        root: layout.root.clone(),
        version: info.latest_version,
        app_updated,
    })
}

pub fn spawn_helper(prepared: &PreparedLauncherUpdate) -> Result<(), String> {
    let script = prepared
        .script_path
        .to_str()
        .ok_or_else(|| "The update script path contains unsupported characters.".to_string())?;

    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
            script,
        ])
        .current_dir(&prepared.root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start the launcher update helper: {e}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn tar_command(args: &[&str]) -> Result<std::process::Output, String> {
    let mut command = Command::new("tar.exe");
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    command
        .output()
        .map_err(|e| format!("cannot run tar.exe: {e}"))
}

fn validate_zip_entries(zip_path: &Path) -> Result<(), String> {
    let zip = zip_path
        .to_str()
        .ok_or_else(|| "The update package path contains unsupported characters.".to_string())?;
    let output = tar_command(&["-tf", zip])?;

    if !output.status.success() {
        return Err(format!(
            "The launcher package is not a valid ZIP archive: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let list = String::from_utf8_lossy(&output.stdout);
    for raw in list.lines() {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let normalised = entry.replace('\\', "/");

        if normalised.starts_with('/') || normalised.starts_with("//") {
            return Err(format!("The launcher package contains an unsafe path: {entry}"));
        }
        if normalised
            .as_bytes()
            .get(1)
            .map(|byte| *byte == b':')
            .unwrap_or(false)
        {
            return Err(format!("The launcher package contains an unsafe path: {entry}"));
        }
        if normalised.split('/').any(|segment| segment == "..") {
            return Err(format!("The launcher package contains an unsafe path: {entry}"));
        }
    }

    Ok(())
}

fn extract_zip(zip_path: &Path, destination: &Path) -> Result<(), String> {
    let zip = zip_path
        .to_str()
        .ok_or_else(|| "The update package path contains unsupported characters.".to_string())?;
    let dest = destination
        .to_str()
        .ok_or_else(|| "The extraction path contains unsupported characters.".to_string())?;
    let output = tar_command(&["-xf", zip, "-C", dest])?;

    if !output.status.success() {
        return Err(format!(
            "The launcher package could not be extracted: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    Ok(())
}

fn resolve_bundle_root(extract_dir: &Path) -> PathBuf {
    if extract_dir.join("infoshop-pos.exe").exists() || extract_dir.join("launcher.env").exists() {
        return extract_dir.to_path_buf();
    }

    if let Ok(entries) = fs::read_dir(extract_dir) {
        let dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.is_dir())
            .collect();

        if dirs.len() == 1
            && (dirs[0].join("infoshop-pos.exe").exists()
                || dirs[0].join("launcher.env").exists())
        {
            return dirs[0].clone();
        }
    }

    extract_dir.to_path_buf()
}

fn validate_bundle_root(root: &Path) -> Result<(), String> {
    let required = [
        ("infoshop-pos.exe", "infoshop-pos.exe"),
        ("launcher.env", "launcher.env"),
        ("php/php.exe", "php/php.exe"),
        ("app/artisan", "app/artisan"),
    ];

    let mut missing = Vec::new();
    for (relative, label) in required {
        if !root.join(relative).exists() {
            missing.push(label);
        }
    }

    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "The launcher package is incomplete. Missing: {}",
            missing.join(", ")
        ))
    }
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn build_install_script(
    root: &Path,
    staging: &Path,
    pid: u32,
    stamp: &str,
    preserve_app: bool,
    app_updated: bool,
) -> String {
    let template = r#"$ErrorActionPreference = 'Stop'
$root = __ROOT__
$staging = __STAGING__
$waitPid = __PID__
$preserveApp = __PRESERVE_APP__
$appUpdated = __APP_UPDATED__
$stamp = __STAMP__
$logFile = Join-Path $root 'data\logs\update.log'
$exePath = Join-Path $root 'infoshop-pos.exe'
$movedDirs = @()
$backedFiles = @()

function Log([string]$message) {
  try {
    $dir = Split-Path -Parent $logFile
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    Add-Content -LiteralPath $logFile -Value ("[" + (Get-Date -Format 'yyyy-MM-dd HH:mm:ss') + "] " + $message)
  } catch { }
}

try {
  Log "launcher update waiting for process $waitPid to exit"
  $deadline = (Get-Date).AddSeconds(90)
  while (Get-Process -Id $waitPid -ErrorAction SilentlyContinue) {
    if ((Get-Date) -gt $deadline) { break }
    Start-Sleep -Milliseconds 300
  }

  Log "copying launcher update from $staging"

  if (Test-Path -LiteralPath $exePath) {
    $exeBackup = $exePath + '.bak-' + $stamp
    Copy-Item -LiteralPath $exePath -Destination $exeBackup -Force
    $backedFiles += @{ Original = $exePath; Backup = $exeBackup }
  }

  foreach ($item in Get-ChildItem -LiteralPath $staging -Force) {
    if ($item.Name -eq 'data' -or $item.Name -eq 'app') { continue }
    $target = Join-Path $root $item.Name

    if ($item.PSIsContainer) {
      $old = $target + '.old-' + $stamp
      if (Test-Path -LiteralPath $target) {
        Rename-Item -LiteralPath $target -NewName ($item.Name + '.old-' + $stamp)
        $movedDirs += @{ Target = $target; Old = $old }
      }
      Copy-Item -LiteralPath $item.FullName -Destination $target -Recurse -Force
    } else {
      if (Test-Path -LiteralPath $target) {
        $backup = $target + '.bak-' + $stamp
        Copy-Item -LiteralPath $target -Destination $backup -Force
        $backedFiles += @{ Original = $target; Backup = $backup }
      }
      Copy-Item -LiteralPath $item.FullName -Destination $target -Force
    }
  }

  if ($appUpdated -and -not $preserveApp) {
    Log 'installing newer bundled app files'
    $stagedApp = Join-Path $staging 'app'
    $targetApp = Join-Path $root 'app'
    $customCssPath = Join-Path $targetApp 'public\css\custom.css'
    $customCss = $null
    if (Test-Path -LiteralPath $customCssPath) { $customCss = Get-Content -LiteralPath $customCssPath -Raw }

    foreach ($child in Get-ChildItem -LiteralPath $stagedApp -Force) {
      if ($child.Name -eq 'storage' -or $child.Name -eq '.env') { continue }

      if ($child.Name -eq 'public') {
        $pub = Join-Path $targetApp 'public'
        if (-not (Test-Path -LiteralPath $pub)) { New-Item -ItemType Directory -Force -Path $pub | Out-Null }
        foreach ($p in Get-ChildItem -LiteralPath $pub -Force) {
          if ($p.Name -eq 'storage' -or $p.Name -eq 'hot') { continue }
          Remove-Item -LiteralPath $p.FullName -Recurse -Force
        }
        foreach ($p in Get-ChildItem -LiteralPath $child.FullName -Force) {
          if ($p.Name -eq 'storage' -or $p.Name -eq 'hot') { continue }
          $dst = Join-Path $pub $p.Name
          if ($p.PSIsContainer) { Copy-Item -LiteralPath $p.FullName -Destination $dst -Recurse -Force }
          else { Copy-Item -LiteralPath $p.FullName -Destination $dst -Force }
        }
        continue
      }

      $dst = Join-Path $targetApp $child.Name
      if (Test-Path -LiteralPath $dst) { Remove-Item -LiteralPath $dst -Recurse -Force }
      if ($child.PSIsContainer) { Copy-Item -LiteralPath $child.FullName -Destination $dst -Recurse -Force }
      else { Copy-Item -LiteralPath $child.FullName -Destination $dst -Force }
    }

    if ($null -ne $customCss) {
      New-Item -ItemType Directory -Force -Path (Split-Path -Parent $customCssPath) | Out-Null
      Set-Content -LiteralPath $customCssPath -Value $customCss -NoNewline
    }

    $cacheDir = Join-Path $targetApp 'bootstrap\cache'
    if (Test-Path -LiteralPath $cacheDir) {
      Get-ChildItem -LiteralPath $cacheDir -File -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
    }

    Set-Content -LiteralPath (Join-Path $root 'data\app-updated.pending') -Value '1'
  }

  foreach ($entry in $movedDirs) {
    if (Test-Path -LiteralPath $entry.Old) { Remove-Item -LiteralPath $entry.Old -Recurse -Force -ErrorAction SilentlyContinue }
  }
  foreach ($entry in $backedFiles) {
    if ($entry.Original -ne $exePath -and (Test-Path -LiteralPath $entry.Backup)) {
      Remove-Item -LiteralPath $entry.Backup -Force -ErrorAction SilentlyContinue
    }
  }
  if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue }

  Log "update installed; starting InfoShop"
  Start-Process -FilePath $exePath -WorkingDirectory $root
} catch {
  Log ("ERROR: " + $_.Exception.Message)
  foreach ($entry in $movedDirs) {
    try {
      if (Test-Path -LiteralPath $entry.Target) { Remove-Item -LiteralPath $entry.Target -Recurse -Force -ErrorAction SilentlyContinue }
      if (Test-Path -LiteralPath $entry.Old) { Rename-Item -LiteralPath $entry.Old -NewName (Split-Path -Leaf $entry.Target) }
    } catch { }
  }
  foreach ($entry in $backedFiles) {
    try {
      if (Test-Path -LiteralPath $entry.Backup) { Copy-Item -LiteralPath $entry.Backup -Destination $entry.Original -Force }
    } catch { }
  }
  try {
    if (Test-Path -LiteralPath $exePath) { Start-Process -FilePath $exePath -WorkingDirectory $root }
  } catch { }
}
"#;

    template
        .replace("__ROOT__", &ps_quote(&root.to_string_lossy()))
        .replace("__STAGING__", &ps_quote(&staging.to_string_lossy()))
        .replace("__PID__", &pid.to_string())
        .replace("__PRESERVE_APP__", if preserve_app { "$true" } else { "$false" })
        .replace("__APP_UPDATED__", if app_updated { "$true" } else { "$false" })
        .replace("__STAMP__", &ps_quote(stamp))
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn version_comparison_handles_multi_digit_parts() {
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.6.7", "1.6.7"));
        assert!(!is_newer("1.6.6", "1.6.7"));
        assert!(is_newer("v1.7.0", "1.6.7"));
    }
}
