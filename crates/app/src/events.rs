//! Typed event names and payloads emitted from the Tauri backend to the frontend UI.

use pdf2word_core::{OcrLanguage, PdfiumDownloadStage, TextBlock};
use serde::Serialize;

pub const EVENT_PDFIUM_DOWNLOAD_PROGRESS: &str = "pdfium-download-progress";
pub const EVENT_MODEL_DOWNLOAD_PROGRESS: &str = "model-download-progress";
pub const EVENT_CONVERSION_PROGRESS: &str = "conversion-progress";
pub const EVENT_PAGE_PREVIEW: &str = "conversion-page-preview";
pub const EVENT_LOG: &str = "conversion-log";
pub const EVENT_CONVERSION_COMPLETE: &str = "conversion-complete";
pub const EVENT_CONVERSION_ERROR: &str = "conversion-error";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfiumDownloadProgressEvent {
    pub asset_name: String,
    pub library_filename: String,
    pub stage: PdfiumDownloadStage,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelDownloadProgressEvent {
    pub language: OcrLanguage,
    pub file_name: String,
    pub file_index: usize,
    pub total_files: usize,
    pub bytes_downloaded: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionProgressEvent {
    pub file_index: usize,
    pub total_files: usize,
    pub file_path: String,
    pub status: String,
    pub page_number: usize,
    pub pages_processed: usize,
    pub total_pages: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PagePreviewEvent {
    pub file_path: String,
    pub page_number: usize,
    pub total_pages: usize,
    pub preview_png_base64: Option<String>,
    pub plain_text: String,
    pub blocks: Vec<TextBlock>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEvent {
    pub level: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionCompleteEvent {
    pub total_files: usize,
    pub succeeded_files: usize,
    pub cancelled: bool,
    pub output_dir: String,
    pub output_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionErrorEvent {
    pub file_path: Option<String>,
    pub message: String,
}
