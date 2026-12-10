//! Reusable PDF-to-Word conversion pipeline backed by PDFium, PaddleOCR ONNX, and `docx-rs`.

pub mod docx_writer;
pub mod elements;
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

pub use elements::{
    DashStyle, ImageElement, LineCap, LineJoin, PageContent, PageElement, PathCommand,
    PositionedTextBox, RectPt, RgbaColor, ShapeGeometryKind, TextLine, TextSpan, VectorShape,
};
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

        let (rgb_image, mut page_content) =
            renderer.render_and_extract_page(&config.input_pdf, page_number, config.dpi)?;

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

        let img_width = rgb_image.width() as f32;
        let img_height = rgb_image.height() as f32;

        let page_layout = if page_content.has_text() {
            // Digital PDF page: native text + vector shapes + lines + pictures extracted directly.
            drop(rgb_image);

            let native_boxes = text_boxes_from_page_content(&page_content);
            let mut layout =
                reconstruct_page_layout(page_number, &native_boxes, page_content.width_pt);
            let (shapes, images, text_boxes) = page_content.element_counts();
            on_event(ConversionEvent::Log {
                message: format!(
                    "Page {page_number}: extracted {shapes} shape(s), {images} picture(s), {text_boxes} editable text box(es)"
                ),
            });
            layout.elements = Some(page_content);
            layout
        } else {
            // Scanned or outlined-text page: run PaddleOCR.
            let boxes = engine.recognize(&rgb_image).map_err(|err| match err {
                CoreError::OcrInferenceFailed { message, .. } => CoreError::OcrInferenceFailed {
                    page: page_number,
                    message,
                },
                other => other,
            })?;
            // Release the full-resolution page buffer before starting the next page.
            drop(rgb_image);

            let mut layout = reconstruct_page_layout(page_number, &boxes, img_width);

            if !page_content.elements.is_empty() && !page_content.is_pure_full_page_scan() {
                // Keep extracted shapes/images and overlay OCR text as editable positioned text boxes.
                let next_z = page_content
                    .elements
                    .iter()
                    .map(PageElement::z_index)
                    .max()
                    .map_or(0, |z| z + 1);
                let ocr_frags = ocr_boxes_to_raw_fragments(
                    &boxes,
                    img_width,
                    img_height,
                    page_content.width_pt,
                    page_content.height_pt,
                    next_z,
                );
                for tb in elements::group_text_fragments_into_boxes(ocr_frags) {
                    page_content.elements.push(PageElement::TextBox(tb));
                }
                page_content.used_ocr = true;
                page_content.sort_by_z_order();
                let (shapes, images, text_boxes) = page_content.element_counts();
                on_event(ConversionEvent::Log {
                    message: format!(
                        "Page {page_number}: extracted {shapes} shape(s), {images} picture(s), {text_boxes} OCR text box(es)"
                    ),
                });
                layout.elements = Some(page_content);
            }
            layout
        };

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

fn text_boxes_from_page_content(content: &PageContent) -> Vec<TextBox> {
    let mut out = Vec::new();
    for el in &content.elements {
        if let PageElement::TextBox(tb) = el {
            for line in &tb.lines {
                let text = line.plain_text();
                if !text.trim().is_empty() {
                    out.push(TextBox {
                        bbox: BoundingBox::new(
                            line.bounds.x,
                            line.bounds.y,
                            line.bounds.right(),
                            line.bounds.bottom(),
                        ),
                        text,
                        confidence: 1.0,
                    });
                }
            }
        }
    }
    out
}

fn ocr_boxes_to_raw_fragments(
    boxes: &[TextBox],
    img_width: f32,
    img_height: f32,
    page_width_pt: f32,
    page_height_pt: f32,
    start_z: usize,
) -> Vec<elements::RawTextFragment> {
    let sx = page_width_pt / img_width.max(1.0);
    let sy = page_height_pt / img_height.max(1.0);

    boxes
        .iter()
        .enumerate()
        .filter(|(_, b)| !b.text.trim().is_empty())
        .map(|(i, b)| {
            let bounds = RectPt::from_min_max(
                b.bbox.x_min * sx,
                b.bbox.y_min * sy,
                b.bbox.x_max * sx,
                b.bbox.y_max * sy,
            );
            let font_size_pt = (bounds.height * 0.85).clamp(7.0, 120.0);
            elements::RawTextFragment {
                bounds,
                text: b.text.clone(),
                font_family: "Calibri".to_string(),
                font_size_pt,
                bold: false,
                italic: false,
                color: RgbaColor::BLACK,
                z_index: start_z + i,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::crate_version;

    #[test]
    fn crate_version_is_non_empty() {
        assert!(!crate_version().is_empty());
    }
}
