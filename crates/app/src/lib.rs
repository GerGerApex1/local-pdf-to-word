//! Desktop application shell powered by Tauri v2.

mod commands;
mod events;

use commands::{
    cancel_conversion, check_environment, download_models, download_pdfium, open_output_folder,
    set_pdfium_path, start_conversion, AppState,
};
use serde::Serialize;

/// Smoke-check response payload returned by the `ping` IPC command.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResponse {
    pub status: &'static str,
    pub core_version: &'static str,
}

#[tauri::command]
fn ping() -> PingResponse {
    PingResponse {
        status: "ok",
        core_version: pdf2word_core::crate_version(),
    }
}

/// Starts the Tauri v2 desktop application.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let result = tauri::Builder::default()
        .manage(AppState::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            ping,
            check_environment,
            set_pdfium_path,
            download_pdfium,
            download_models,
            start_conversion,
            cancel_conversion,
            open_output_folder,
        ])
        .run(tauri::generate_context!());

    if let Err(err) = result {
        eprintln!("Error while running Local PDF to Word: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::ping;

    #[test]
    fn ping_reports_ok_and_core_version() {
        let resp = ping();
        assert_eq!(resp.status, "ok");
        assert!(!resp.core_version.is_empty());
    }
}
