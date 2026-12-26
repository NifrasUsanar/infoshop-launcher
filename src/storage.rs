//! Keeps the `public/storage` link in place.
//!
//! The Laravel app stores uploads under `storage/app/public` and serves them
//! through `public/storage`. On Windows that link is a directory junction
//! (`mklink /J`), which does not survive the packaging/zip step, and a plain
//! directory copied by robocopy would hide every upload made after install.
//! This module recreates the junction on every start.

use std::path::Path;
use std::process::Command;

use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesW, FILE_ATTRIBUTE_REPARSE_POINT, INVALID_FILE_ATTRIBUTES,
};

use crate::util;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn ensure_public_storage_link(app_dir: &Path) -> Result<(), String> {
    let link = app_dir.join("public").join("storage");
    let target = app_dir.join("storage").join("app").join("public");

    if !target.exists() {
        std::fs::create_dir_all(&target)
            .map_err(|e| format!("cannot create {}: {e}", target.display()))?;
    }

    if is_reparse_point(&link) {
        return Ok(()); // already a junction/symlink
    }

    if link.exists() {
        // Stale directory copied at packaging time: it only holds a snapshot of
        // the uploads, so removing it cannot lose anything the app still needs.
        std::fs::remove_dir_all(&link)
            .map_err(|e| format!("cannot remove stale {}: {e}", link.display()))?;
    }

    create_junction(&link, &target)
}

/// True when the path exists and is a junction or symlink (reparse point).
fn is_reparse_point(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let attributes = unsafe { GetFileAttributesW(wide.as_mut_ptr()) };
    attributes != INVALID_FILE_ATTRIBUTES && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn create_junction(link: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("cannot run mklink: {e}"))?;

    if !status.success() {
        return Err(format!(
            "mklink /J {} {} failed with {status}",
            link.display(),
            target.display()
        ));
    }

    util::log(&format!(
        "created storage junction {} -> {}",
        link.display(),
        target.display()
    ));
    Ok(())
}
