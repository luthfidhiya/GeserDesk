// SPDX-License-Identifier: GPL-3.0-or-later
//! The driver behind the "Extend" choice of the wireless monitor, on this machine.

use geserdesk_app::display_driver::{self, Job, State};

#[tauri::command]
pub async fn display_driver() -> State {
    tauri::async_runtime::spawn_blocking(display_driver::state)
        .await
        .unwrap_or_default()
}

/// Install the driver, or remove it. Windows asks for an administrator's permission, and
/// this returns when it is done.
#[tauri::command]
pub async fn set_display_driver(installed: bool) -> Result<(), String> {
    let job = if installed { Job::Install } else { Job::Remove };
    tauri::async_runtime::spawn_blocking(move || display_driver::run_elevated(job))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
