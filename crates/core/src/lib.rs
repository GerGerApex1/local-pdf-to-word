//! Reusable PDF-to-Word conversion pipeline backed by PDFium, PaddleOCR ONNX, and `docx-rs`.

pub mod docx_writer;
pub mod error;
pub mod layout;
pub mod models;
pub mod ocr;
pub mod page_range;
pub mod pdf;

use std::path::{Path, PathBuf};

use image::RgbImage;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

pub use error::{CoreError, CoreResult};
pub use layout::{reconstruct_page_layout, BlockKind, PageLayout, TextBlock};
pub use models::{
    DownloadProgress, ModelCacheStatus, ModelFileSpec, ModelManager, ModelPaths, ModelRole,
    OcrLanguage,
};
pub use ocr::{BoundingBox, OcrEngine, PaddleOcrEngine, TextBox};
pub use page_range::parse_page_range;
pub use pdf::{
    current_platform_pdfium_asset, discover_pdfium_library, download_pdfium_to_dir,
    encode_preview_png_base64, ensure_pdfium_library, managed_pdfium_dir, PdfRenderer,
    PdfiumAssetSpec, PdfiumDownloadProgress, PdfiumDownloadStage, PdfiumStatus,
};

/// Returns the crate version string from `Cargo.toml`.
#[must_use]
pub fn crate_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Configuration for converting a single PDF document to `.docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionConfig {
    /// Input PDF file path.
    pub input_pdf: PathBuf,
    /// Destination `.docx` file path.
    pub output_docx: PathBuf,
    /// OCR recognition language preset.
    pub language: OcrLanguage,
    /// Rasterization resolution in dots per inch (recommended: `150` or `300`).
    pub dpi: u32,
    /// Optional 1-based page range specification (e.g. `"1-5, 8"`).
    pub page_range: Option<String>,
    /// Optional explicit PDFium shared library path.
    pub pdfium_path: Option<PathBuf>,
    /// Maximum width in pixels for emitted base64 PNG page previews.
    pub preview_max_width: u32,
}

impl ConversionConfig {
    /// Creates a configuration with standard defaults (`300` DPI, `900` px preview width).
    #[must_use]
    pub fn new(input_pdf: PathBuf, output_docx: PathBuf, language: OcrLanguage) -> Self {
        Self {
            input_pdf,
            output_docx,
            language,
            dpi: 300,
            page_range: None,
            pdfium_path: None,
            preview_max_width: 900,
        }
    }
}

/// Incremental pipeline events emitted during PDF-to-DOCX conversion.
#[derive(Debug, Clone)]
pub enum ConversionEvent {
    /// Human-readable diagnostic log line.
    Log { message: String },
    /// Rendering and OCR for a PDF page is about to begin.
    PageStarted {
        page_number: usize,
        processed: usize,
        total: usize,
    },
    /// Rendering, OCR, and layout reconstruction for a page completed.
    PageCompleted {
        page_number: usize,
        processed: usize,
        total: usize,
        preview_png_base64: Option<String>,
        layout: PageLayout,
    },
}

/// Summary returned upon successful conversion of a PDF file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionSummary {
    pub input_pdf: PathBuf,
    pub output_docx: PathBuf,
    pub pages_processed: usize,
    pub total_pdf_pages: usize,
}

/// Streams pages from `config.input_pdf` one at a time, runs `engine`, reconstructs layout,
/// and exports a `.docx` file while honoring `cancel`.
pub fn convert_pdf_with_engine<E, F>(
    config: &ConversionConfig,
    engine: &E,
    cancel: &CancellationToken,
    mut on_event: F,
) -> CoreResult<ConversionSummary>
where
    E: OcrEngine + ?Sized,
    F: FnMut(ConversionEvent),
{
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    let renderer = PdfRenderer::new(config.pdfium_path.as_deref())?;
    let total_pdf_pages = renderer.page_count(&config.input_pdf)?;
    let selected_pages = parse_page_range(config.page_range.as_deref(), total_pdf_pages)?;
    let total_selected = selected_pages.len();

    on_event(ConversionEvent::Log {
        message: format!(
            "Opened '{}' ({} total pages; converting {} page(s) at {} DPI)",
            config.input_pdf.display(),
            total_pdf_pages,
            total_selected,
            config.dpi
        ),
    });

    let mut layouts = Vec::with_capacity(total_selected);

    for (idx, page_number) in selected_pages.into_iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        on_event(ConversionEvent::PageStarted {
            page_number,
            processed: idx,
            total: total_selected,
        });

        let rgb_image = renderer.render_page(&config.input_pdf, page_number, config.dpi)?;

        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let preview_b64 = if config.preview_max_width > 0 {
            Some(encode_preview_png_base64(
                &rgb_image,
                config.preview_max_width,
            )?)
        } else {
            None
        };

        let boxes = engine.recognize(&rgb_image).map_err(|err| match err {
            CoreError::OcrInferenceFailed { message, .. } => CoreError::OcrInferenceFailed {
                page: page_number,
                message,
            },
            other => other,
        })?;

        let page_width = rgb_image.width() as f32;
        // Release the full-resolution page buffer before starting the next page.
        drop(rgb_image);

        let page_layout = reconstruct_page_layout(page_number, &boxes, page_width);

        on_event(ConversionEvent::PageCompleted {
            page_number,
            processed: idx + 1,
            total: total_selected,
            preview_png_base64: preview_b64,
            layout: page_layout.clone(),
        });

        layouts.push(page_layout);
    }

    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    docx_writer::write_docx(&layouts, &config.output_docx)?;

    on_event(ConversionEvent::Log {
        message: format!("Saved Word document to '{}'", config.output_docx.display()),
    });

    Ok(ConversionSummary {
        input_pdf: config.input_pdf.clone(),
        output_docx: config.output_docx.clone(),
        pages_processed: layouts.len(),
        total_pdf_pages,
    })
}

/// Converts pre-rendered RGB pages through `engine`, layout reconstruction, and `.docx` export.
/// Useful for deterministic integration testing independent of an installed PDFium binary.
pub fn convert_rendered_pages_with_engine<E>(
    pages: &[(usize, RgbImage)],
    output_docx: &Path,
    engine: &E,
    cancel: &CancellationToken,
) -> CoreResult<Vec<PageLayout>>
where
    E: OcrEngine + ?Sized,
{
    let mut layouts = Vec::with_capacity(pages.len());

    for (page_number, image) in pages {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled);
        }

        let boxes = engine.recognize(image)?;
        let page_layout = reconstruct_page_layout(*page_number, &boxes, image.width() as f32);
        layouts.push(page_layout);
    }

    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    docx_writer::write_docx(&layouts, output_docx)?;
    Ok(layouts)
}

#[cfg(test)]
mod tests {
    use super::crate_version;

    #[test]
    fn crate_version_is_non_empty() {
        assert!(!crate_version().is_empty());
    }
}
