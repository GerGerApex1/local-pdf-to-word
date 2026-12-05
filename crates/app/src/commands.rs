//! Asynchronous Tauri IPC commands for environment diagnostics, model caching,
//! PDF-to-DOCX batch conversion, cancellation, and folder opening.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pdf2word_core::{
    convert_pdf_with_engine, discover_pdfium_library, ensure_pdfium_library, ConversionConfig,
    ConversionEvent, CoreError, ModelCacheStatus, ModelManager, OcrLanguage, PaddleOcrEngine,
    PdfiumStatus,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

use crate::events::{
    ConversionCompleteEvent, ConversionErrorEvent, ConversionProgressEvent, LogEvent,
    ModelDownloadProgressEvent, PagePreviewEvent, PdfiumDownloadProgressEvent,
    EVENT_CONVERSION_COMPLETE, EVENT_CONVERSION_ERROR, EVENT_CONVERSION_PROGRESS, EVENT_LOG,
    EVENT_MODEL_DOWNLOAD_PROGRESS, EVENT_PAGE_PREVIEW, EVENT_PDFIUM_DOWNLOAD_PROGRESS,
};

/// Shared application state managed by Tauri.
#[derive(Default)]
pub struct AppState {
    pub active_cancel: Arc<AsyncMutex<Option<CancellationToken>>>,
    pub custom_pdfium_path: Mutex<Option<PathBuf>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentStatus {
    pub pdfium: PdfiumStatus,
    pub models: ModelCacheStatus,
    pub default_output_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchConversionRequest {
    pub files: Vec<PathBuf>,
    pub output_dir: Option<PathBuf>,
    pub language: OcrLanguage,
    pub dpi: u32,
    pub page_range: Option<String>,
}

fn read_custom_pdfium_path(state: &AppState) -> Result<Option<PathBuf>, String> {
    state
        .custom_pdfium_path
        .lock()
        .map(|guard| guard.clone())
        .map_err(|_| "Internal lock error reading PDFium path".to_string())
}

fn default_output_directory(app: &AppHandle) -> PathBuf {
    app.path()
        .document_dir()
        .or_else(|_| app.path().desktop_dir())
        .or_else(|_| std::env::current_dir().map_err(tauri::Error::Io))
        .unwrap_or_else(|_| PathBuf::from("."))
}

fn build_environment_status(
    app: &AppHandle,
    custom_pdfium: Option<&Path>,
    language: OcrLanguage,
) -> Result<EnvironmentStatus, String> {
    let pdfium = discover_pdfium_library(custom_pdfium);
    let manager = ModelManager::new().map_err(|e| e.to_string())?;
    let models = manager.status(language);
    Ok(EnvironmentStatus {
        pdfium,
        models,
        default_output_dir: default_output_directory(app),
    })
}

fn emit_log(app: &AppHandle, level: &'static str, message: impl Into<String>) {
    let _ = app.emit(
        EVENT_LOG,
        LogEvent {
            level,
            message: message.into(),
        },
    );
}

fn unique_output_docx_path(
    input_pdf: &Path,
    output_dir: &Path,
    used_names: &mut HashSet<PathBuf>,
) -> PathBuf {
    let stem = input_pdf
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("converted");

    let mut candidate = output_dir.join(format!("{stem}.docx"));
    let mut counter = 2_usize;
    while used_names.contains(&candidate) {
        candidate = output_dir.join(format!("{stem}_{counter}.docx"));
        counter += 1;
    }
    used_names.insert(candidate.clone());
    candidate
}

async fn install_cancel_token(state: &AppState) -> Result<CancellationToken, String> {
    let mut guard = state.active_cancel.lock().await;
    if guard.is_some() {
        return Err("Another conversion or download is already in progress.".to_string());
    }
    let token = CancellationToken::new();
    *guard = Some(token.clone());
    Ok(token)
}

async fn clear_cancel_token(holder: &AsyncMutex<Option<CancellationToken>>) {
    let mut guard = holder.lock().await;
    *guard = None;
}

/// Checks whether PDFium and cached PaddleOCR models are ready for `language`.
#[tauri::command]
pub async fn check_environment(
    app: AppHandle,
    state: State<'_, AppState>,
    language: OcrLanguage,
) -> Result<EnvironmentStatus, String> {
    let custom_pdfium = read_custom_pdfium_path(&state)?;
    build_environment_status(&app, custom_pdfium.as_deref(), language)
}

/// Stores a user-selected PDFium shared library path and re-checks environment status.
#[tauri::command]
pub async fn set_pdfium_path(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
    language: OcrLanguage,
) -> Result<EnvironmentStatus, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("Selected PDFium path cannot be empty.".to_string());
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.exists() {
        return Err(format!(
            "Selected path does not exist: {}",
            candidate.display()
        ));
    }

    {
        let mut guard = state
            .custom_pdfium_path
            .lock()
            .map_err(|_| "Internal lock error saving PDFium path".to_string())?;
        *guard = Some(candidate.clone());
    }

    build_environment_status(&app, Some(candidate.as_path()), language)
}

/// Downloads and extracts the precompiled platform PDFium shared library from
/// `bblanchon/pdfium-binaries` into the local app-data cache if not already present.
#[tauri::command]
pub async fn download_pdfium(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<PdfiumStatus, String> {
    let custom_pdfium = read_custom_pdfium_path(&state)?;
    let existing = discover_pdfium_library(custom_pdfium.as_deref());
    if existing.available {
        return Ok(existing);
    }

    let token = install_cancel_token(&state).await?;
    let cancel_holder = Arc::clone(&state.active_cancel);

    let result = async {
        emit_log(
            &app,
            "info",
            "Downloading precompiled PDFium library from bblanchon/pdfium-binaries...",
        );

        let app_clone = app.clone();
        let status = ensure_pdfium_library(custom_pdfium.as_deref(), &token, |progress| {
            let _ = app_clone.emit(
                EVENT_PDFIUM_DOWNLOAD_PROGRESS,
                PdfiumDownloadProgressEvent {
                    asset_name: progress.asset_name,
                    library_filename: progress.library_filename,
                    stage: progress.stage,
                    bytes_downloaded: progress.bytes_downloaded,
                    total_bytes: progress.total_bytes,
                },
            );
        })
        .await
        .map_err(|e| e.to_string())?;

        if let Some(ref resolved) = status.resolved_path {
            emit_log(
                &app,
                "info",
                format!("PDFium ready at '{}'.", resolved.display()),
            );
        } else {
            emit_log(&app, "info", "PDFium shared library is ready.");
        }

        Ok(status)
    }
    .await;

    clear_cancel_token(&cancel_holder).await;
    result
}

/// Downloads and SHA-256-verifies PaddleOCR ONNX models for `language` without blocking the UI.
#[tauri::command]
pub async fn download_models(
    app: AppHandle,
    state: State<'_, AppState>,
    language: OcrLanguage,
) -> Result<ModelCacheStatus, String> {
    let token = install_cancel_token(&state).await?;
    let cancel_holder = Arc::clone(&state.active_cancel);

    let result = async {
        let manager = ModelManager::new().map_err(|e| e.to_string())?;
        emit_log(
            &app,
            "info",
            format!("Starting model download for {}...", language.display_name()),
        );

        let app_clone = app.clone();
        manager
            .ensure_models(language, &token, |progress| {
                let _ = app_clone.emit(
                    EVENT_MODEL_DOWNLOAD_PROGRESS,
                    ModelDownloadProgressEvent {
                        language,
                        file_name: progress.file_name,
                        file_index: progress.file_index,
                        total_files: progress.total_files,
                        bytes_downloaded: progress.bytes_downloaded,
                        total_bytes: progress.total_bytes,
                    },
                );
            })
            .await
            .map_err(|e| e.to_string())?;

        emit_log(
            &app,
            "info",
            format!("Verified PaddleOCR models for {}.", language.display_name()),
        );
        Ok(manager.status(language))
    }
    .await;

    clear_cancel_token(&cancel_holder).await;
    result
}

/// Starts a background PDF-to-DOCX batch conversion job and immediately returns while
/// streaming progress, page previews, and logs via Tauri events.
#[tauri::command]
pub async fn start_conversion(
    app: AppHandle,
    state: State<'_, AppState>,
    request: BatchConversionRequest,
) -> Result<(), String> {
    if request.files.is_empty() {
        return Err("Add at least one PDF file to the queue before converting.".to_string());
    }

    let dpi = if request.dpi == 0 {
        300
    } else {
        request.dpi.clamp(72, 600)
    };

    let output_dir = match request.output_dir {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => request
            .files
            .first()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| default_output_directory(&app)),
    };

    let custom_pdfium = read_custom_pdfium_path(&state)?;
    let token = install_cancel_token(&state).await?;
    let cancel_holder = Arc::clone(&state.active_cancel);

    tauri::async_runtime::spawn(async move {
        run_batch_conversion(
            app,
            request.files,
            output_dir,
            request.language,
            dpi,
            request.page_range,
            custom_pdfium,
            token,
        )
        .await;
        clear_cancel_token(&cancel_holder).await;
    });

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_batch_conversion(
    app: AppHandle,
    files: Vec<PathBuf>,
    output_dir: PathBuf,
    language: OcrLanguage,
    dpi: u32,
    page_range: Option<String>,
    custom_pdfium: Option<PathBuf>,
    token: CancellationToken,
) {
    let total_files = files.len();

    let manager = match ModelManager::new() {
        Ok(m) => m,
        Err(err) => {
            let _ = app.emit(
                EVENT_CONVERSION_ERROR,
                ConversionErrorEvent {
                    file_path: None,
                    message: err.to_string(),
                },
            );
            return;
        }
    };

    let model_paths = match manager.resolve_cached_paths(language) {
        Ok(paths) => paths,
        Err(err) => {
            emit_log(&app, "error", err.to_string());
            let _ = app.emit(
                EVENT_CONVERSION_ERROR,
                ConversionErrorEvent {
                    file_path: None,
                    message: format!(
                        "{err}. Click 'Download Models' in the setup banner before converting."
                    ),
                },
            );
            return;
        }
    };

    let pdfium_status = discover_pdfium_library(custom_pdfium.as_deref());
    if !pdfium_status.available {
        emit_log(
            &app,
            "info",
            "PDFium shared library not found locally. Downloading automatically from bblanchon/pdfium-binaries...",
        );

        let app_clone = app.clone();
        match ensure_pdfium_library(custom_pdfium.as_deref(), &token, |progress| {
            let _ = app_clone.emit(
                EVENT_PDFIUM_DOWNLOAD_PROGRESS,
                PdfiumDownloadProgressEvent {
                    asset_name: progress.asset_name,
                    library_filename: progress.library_filename,
                    stage: progress.stage,
                    bytes_downloaded: progress.bytes_downloaded,
                    total_bytes: progress.total_bytes,
                },
            );
        })
        .await
        {
            Ok(status) => {
                if let Some(ref resolved) = status.resolved_path {
                    emit_log(
                        &app,
                        "info",
                        format!("Downloaded PDFium to '{}'.", resolved.display()),
                    );
                }
            }
            Err(CoreError::Cancelled) => {
                emit_log(&app, "warn", "PDFium download cancelled by user.");
                let _ = app.emit(
                    EVENT_CONVERSION_COMPLETE,
                    ConversionCompleteEvent {
                        total_files,
                        succeeded_files: 0,
                        cancelled: true,
                        output_dir: output_dir.display().to_string(),
                        output_files: Vec::new(),
                    },
                );
                return;
            }
            Err(err) => {
                let msg = format!(
                    "Automatic PDFium download failed: {err}. Use 'Locate PDFium' to pick a local binary."
                );
                emit_log(&app, "error", &msg);
                let _ = app.emit(
                    EVENT_CONVERSION_ERROR,
                    ConversionErrorEvent {
                        file_path: None,
                        message: msg,
                    },
                );
                let _ = app.emit(
                    EVENT_CONVERSION_COMPLETE,
                    ConversionCompleteEvent {
                        total_files,
                        succeeded_files: 0,
                        cancelled: false,
                        output_dir: output_dir.display().to_string(),
                        output_files: Vec::new(),
                    },
                );
                return;
            }
        }
    }

    emit_log(
        &app,
        "info",
        format!(
            "Loading PaddleOCR ONNX engine ({})...",
            language.display_name()
        ),
    );

    let engine_res =
        tokio::task::spawn_blocking(move || PaddleOcrEngine::from_model_paths(&model_paths)).await;

    let engine = match engine_res {
        Ok(Ok(engine)) => Arc::new(engine),
        Ok(Err(err)) => {
            let msg = err.to_string();
            emit_log(&app, "error", &msg);
            let _ = app.emit(
                EVENT_CONVERSION_ERROR,
                ConversionErrorEvent {
                    file_path: None,
                    message: msg,
                },
            );
            return;
        }
        Err(join_err) => {
            let msg = format!("OCR initialization task panicked: {join_err}");
            emit_log(&app, "error", &msg);
            let _ = app.emit(
                EVENT_CONVERSION_ERROR,
                ConversionErrorEvent {
                    file_path: None,
                    message: msg,
                },
            );
            return;
        }
    };

    let mut used_outputs = HashSet::new();
    let mut succeeded_files = 0_usize;
    let mut output_files = Vec::new();
    let mut was_cancelled = false;

    for (file_idx, input_pdf) in files.into_iter().enumerate() {
        if token.is_cancelled() {
            was_cancelled = true;
            break;
        }

        let file_path_str = input_pdf.display().to_string();
        let output_docx = unique_output_docx_path(&input_pdf, &output_dir, &mut used_outputs);

        let _ = app.emit(
            EVENT_CONVERSION_PROGRESS,
            ConversionProgressEvent {
                file_index: file_idx + 1,
                total_files,
                file_path: file_path_str.clone(),
                status: "starting".to_string(),
                page_number: 0,
                pages_processed: 0,
                total_pages: 0,
            },
        );

        let config = ConversionConfig {
            input_pdf,
            output_docx: output_docx.clone(),
            language,
            dpi,
            page_range: page_range.clone(),
            pdfium_path: custom_pdfium.clone(),
            preview_max_width: 900,
        };

        let engine_ref = Arc::clone(&engine);
        let cancel_ref = token.clone();
        let app_ref = app.clone();
        let file_str_for_events = file_path_str.clone();

        let join_result = tokio::task::spawn_blocking(move || {
            convert_pdf_with_engine(&config, engine_ref.as_ref(), &cancel_ref, |ev| match ev {
                ConversionEvent::Log { message } => {
                    emit_log(&app_ref, "info", message);
                }
                ConversionEvent::PageStarted {
                    page_number,
                    processed,
                    total,
                } => {
                    let _ = app_ref.emit(
                        EVENT_CONVERSION_PROGRESS,
                        ConversionProgressEvent {
                            file_index: file_idx + 1,
                            total_files,
                            file_path: file_str_for_events.clone(),
                            status: "processing".to_string(),
                            page_number,
                            pages_processed: processed,
                            total_pages: total,
                        },
                    );
                }
                ConversionEvent::PageCompleted {
                    page_number,
                    processed,
                    total,
                    preview_png_base64,
                    layout,
                } => {
                    let _ = app_ref.emit(
                        EVENT_CONVERSION_PROGRESS,
                        ConversionProgressEvent {
                            file_index: file_idx + 1,
                            total_files,
                            file_path: file_str_for_events.clone(),
                            status: "processing".to_string(),
                            page_number,
                            pages_processed: processed,
                            total_pages: total,
                        },
                    );
                    let _ = app_ref.emit(
                        EVENT_PAGE_PREVIEW,
                        PagePreviewEvent {
                            file_path: file_str_for_events.clone(),
                            page_number,
                            total_pages: total,
                            preview_png_base64,
                            plain_text: layout.plain_text,
                            blocks: layout.blocks,
                        },
                    );
                }
            })
        })
        .await;

        match join_result {
            Ok(Ok(summary)) => {
                succeeded_files += 1;
                let out_str = summary.output_docx.display().to_string();
                output_files.push(out_str);
                let _ = app.emit(
                    EVENT_CONVERSION_PROGRESS,
                    ConversionProgressEvent {
                        file_index: file_idx + 1,
                        total_files,
                        file_path: file_path_str,
                        status: "done".to_string(),
                        page_number: summary.pages_processed,
                        pages_processed: summary.pages_processed,
                        total_pages: summary.pages_processed,
                    },
                );
            }
            Ok(Err(CoreError::Cancelled)) => {
                was_cancelled = true;
                emit_log(&app, "warn", "Conversion cancelled by user.");
                let _ = app.emit(
                    EVENT_CONVERSION_PROGRESS,
                    ConversionProgressEvent {
                        file_index: file_idx + 1,
                        total_files,
                        file_path: file_path_str,
                        status: "cancelled".to_string(),
                        page_number: 0,
                        pages_processed: 0,
                        total_pages: 0,
                    },
                );
                break;
            }
            Ok(Err(err)) => {
                let msg = err.to_string();
                emit_log(&app, "error", format!("{file_path_str}: {msg}"));
                let _ = app.emit(
                    EVENT_CONVERSION_PROGRESS,
                    ConversionProgressEvent {
                        file_index: file_idx + 1,
                        total_files,
                        file_path: file_path_str.clone(),
                        status: "error".to_string(),
                        page_number: 0,
                        pages_processed: 0,
                        total_pages: 0,
                    },
                );
                let _ = app.emit(
                    EVENT_CONVERSION_ERROR,
                    ConversionErrorEvent {
                        file_path: Some(file_path_str),
                        message: msg,
                    },
                );
            }
            Err(join_err) => {
                let msg = format!("Worker thread failed: {join_err}");
                emit_log(&app, "error", &msg);
                let _ = app.emit(
                    EVENT_CONVERSION_ERROR,
                    ConversionErrorEvent {
                        file_path: Some(file_path_str),
                        message: msg,
                    },
                );
            }
        }
    }

    let _ = app.emit(
        EVENT_CONVERSION_COMPLETE,
        ConversionCompleteEvent {
            total_files,
            succeeded_files,
            cancelled: was_cancelled,
            output_dir: output_dir.display().to_string(),
            output_files,
        },
    );
}

/// Requests cancellation of any active conversion or model download task.
#[tauri::command]
pub async fn cancel_conversion(state: State<'_, AppState>) -> Result<bool, String> {
    let guard = state.active_cancel.lock().await;
    if let Some(token) = guard.as_ref() {
        token.cancel();
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Opens the output folder (or reveals an output `.docx` file) in the native file manager.
#[tauri::command]
pub async fn open_output_folder(app: AppHandle, path: String) -> Result<(), String> {
    let target = PathBuf::from(path.trim());
    if !target.exists() {
        return Err(format!("Output path does not exist: {}", target.display()));
    }

    if target.is_dir() {
        app.opener()
            .open_path(target.to_string_lossy().as_ref(), None::<&str>)
            .map_err(|e| format!("Failed to open folder: {e}"))
    } else {
        app.opener()
            .reveal_item_in_dir(&target)
            .map_err(|e| format!("Failed to reveal file: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::unique_output_docx_path;
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn unique_output_docx_path_avoids_batch_collisions() {
        let mut used = HashSet::new();
        let out_dir = Path::new("out");
        let first = unique_output_docx_path(Path::new("/a/report.pdf"), out_dir, &mut used);
        let second = unique_output_docx_path(Path::new("/b/report.pdf"), out_dir, &mut used);
        assert_eq!(first, out_dir.join("report.docx"));
        assert_eq!(second, out_dir.join("report_2.docx"));
    }
}
