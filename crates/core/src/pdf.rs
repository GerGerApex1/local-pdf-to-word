//! Streaming PDF rasterizer and graceful PDFium library discovery.

use std::ffi::OsString;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use directories::ProjectDirs;
use image::imageops::FilterType;
use image::{ImageFormat, RgbImage};
use pdfium_render::prelude::*;
use serde::Serialize;

use crate::error::{CoreError, CoreResult};

/// Environment variable allowing users or packagers to specify a custom PDFium library path.
pub const PDFIUM_LIB_PATH_ENV: &str = "PDFIUM_LIB_PATH";

/// Process-wide initialized PDFium instance paired with its resolved library path (if loaded by path).
static PDFIUM_INSTANCE: OnceLock<(Pdfium, Option<PathBuf>)> = OnceLock::new();
static PDFIUM_INIT_LOCK: Mutex<()> = Mutex::new(());

/// Discovery result for the PDFium shared library.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfiumStatus {
    /// Whether a usable PDFium shared library was found or is already loaded.
    pub available: bool,
    /// Path to the resolved PDFium shared library, when located via filesystem search.
    pub resolved_path: Option<PathBuf>,
    /// Candidate paths inspected during discovery.
    pub searched_paths: Vec<PathBuf>,
}

/// Returns candidate paths for the platform PDFium library in search priority order.
fn candidate_pdfium_paths(custom_path: Option<&Path>) -> Vec<PathBuf> {
    let lib_name: OsString = Pdfium::pdfium_platform_library_name();
    let mut candidates = Vec::new();

    if let Some(path) = custom_path {
        push_library_candidate(&mut candidates, path, &lib_name);
    }

    if let Some(env_val) = std::env::var_os(PDFIUM_LIB_PATH_ENV) {
        if !env_val.is_empty() {
            push_library_candidate(&mut candidates, Path::new(&env_val), &lib_name);
        }
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join(&lib_name));
        }
    }

    if let Some(dirs) = ProjectDirs::from("com", "local-pdf-to-word", "pdf2word") {
        let local_dir = dirs.data_local_dir();
        candidates.push(local_dir.join(&lib_name));
        candidates.push(local_dir.join("pdfium").join(&lib_name));
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(&lib_name));
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.as_os_str().is_empty() {
                candidates.push(dir.join(&lib_name));
            }
        }
    }

    #[cfg(unix)]
    {
        for sys_dir in ["/usr/local/lib", "/usr/lib", "/opt/homebrew/lib"] {
            candidates.push(Path::new(sys_dir).join(&lib_name));
        }
    }

    // Deduplicate while preserving priority order.
    let mut unique = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}

fn push_library_candidate(candidates: &mut Vec<PathBuf>, path: &Path, lib_name: &OsString) {
    if path.is_dir() {
        candidates.push(path.join(lib_name));
    } else {
        candidates.push(path.to_path_buf());
        if path.extension().is_none() {
            candidates.push(path.join(lib_name));
        }
    }
}

/// Probes known paths for the PDFium shared library without panicking.
#[must_use]
pub fn discover_pdfium_library(custom_path: Option<&Path>) -> PdfiumStatus {
    let searched_paths = candidate_pdfium_paths(custom_path);

    if let Some((_, resolved)) = PDFIUM_INSTANCE.get() {
        return PdfiumStatus {
            available: true,
            resolved_path: resolved.clone(),
            searched_paths,
        };
    }

    for candidate in &searched_paths {
        if candidate.is_file() {
            return PdfiumStatus {
                available: true,
                resolved_path: Some(candidate.clone()),
                searched_paths,
            };
        }
    }

    PdfiumStatus {
        available: false,
        resolved_path: None,
        searched_paths,
    }
}

/// Streaming PDF page rasterizer backed by `pdfium-render`.
pub struct PdfRenderer {
    pdfium: &'static Pdfium,
}

impl PdfRenderer {
    /// Initializes PDFium bindings once per process, searching `custom_path` first.
    pub fn new(custom_path: Option<&Path>) -> CoreResult<Self> {
        if let Some((pdfium, _)) = PDFIUM_INSTANCE.get() {
            return Ok(Self { pdfium });
        }

        let _guard = PDFIUM_INIT_LOCK
            .lock()
            .map_err(|_| CoreError::PdfLoadFailed("PDFium initialization mutex poisoned".into()))?;

        if let Some((pdfium, _)) = PDFIUM_INSTANCE.get() {
            return Ok(Self { pdfium });
        }

        let status = discover_pdfium_library(custom_path);
        let mut last_error: Option<String> = None;

        if let Some(ref resolved) = status.resolved_path {
            match Pdfium::bind_to_library(resolved) {
                Ok(bindings) => {
                    let instance = Pdfium::new(bindings);
                    let _ = PDFIUM_INSTANCE.set((instance, Some(resolved.clone())));
                    if let Some((pdfium, _)) = PDFIUM_INSTANCE.get() {
                        return Ok(Self { pdfium });
                    }
                }
                Err(err) => {
                    last_error = Some(format!("{}: {err}", resolved.display()));
                }
            }
        }

        // Fallback to OS dynamic loader resolution (for system-installed PDFium).
        match Pdfium::bind_to_system_library() {
            Ok(bindings) => {
                let instance = Pdfium::new(bindings);
                let fallback_path = Some(PathBuf::from(Pdfium::pdfium_platform_library_name()));
                let _ = PDFIUM_INSTANCE.set((instance, fallback_path));
                if let Some((pdfium, _)) = PDFIUM_INSTANCE.get() {
                    return Ok(Self { pdfium });
                }
            }
            Err(err) => {
                if last_error.is_none() {
                    last_error = Some(err.to_string());
                }
            }
        }

        let mut searched: Vec<String> = status
            .searched_paths
            .into_iter()
            .map(|p| p.display().to_string())
            .collect();
        if let Some(err) = last_error {
            searched.push(format!("system loader ({err})"));
        }

        Err(CoreError::PdfiumNotFound { searched })
    }

    /// Returns the total number of pages in `pdf_path`.
    pub fn page_count(&self, pdf_path: &Path) -> CoreResult<usize> {
        let document = self
            .pdfium
            .load_pdf_from_file(pdf_path, None)
            .map_err(|err| CoreError::PdfLoadFailed(format!("{}: {err}", pdf_path.display())))?;
        usize::try_from(document.pages().len())
            .map_err(|_| CoreError::PdfLoadFailed("PDF reported negative page count".to_string()))
    }

    /// Renders a single 1-based page from `pdf_path` at `dpi`, releasing PDFium page/bitmap handles immediately.
    pub fn render_page(
        &self,
        pdf_path: &Path,
        page_number_1based: usize,
        dpi: u32,
    ) -> CoreResult<RgbImage> {
        if page_number_1based == 0 {
            return Err(CoreError::PdfRenderFailed {
                page: page_number_1based,
                message: "Page numbers are 1-based".to_string(),
            });
        }

        let document = self
            .pdfium
            .load_pdf_from_file(pdf_path, None)
            .map_err(|err| CoreError::PdfLoadFailed(format!("{}: {err}", pdf_path.display())))?;

        let total_pages = usize::try_from(document.pages().len()).map_err(|_| {
            CoreError::PdfLoadFailed("PDF reported negative page count".to_string())
        })?;
        if page_number_1based > total_pages {
            return Err(CoreError::PdfRenderFailed {
                page: page_number_1based,
                message: format!(
                    "Page {page_number_1based} is out of bounds (total pages: {total_pages})"
                ),
            });
        }

        let page_index = PdfPageIndex::try_from(page_number_1based - 1).map_err(|_| {
            CoreError::PdfRenderFailed {
                page: page_number_1based,
                message: "Page index exceeds PDFium page index range".to_string(),
            }
        })?;

        let page = document
            .pages()
            .get(page_index)
            .map_err(|err| CoreError::PdfRenderFailed {
                page: page_number_1based,
                message: err.to_string(),
            })?;

        let scale = (dpi.max(72) as f32) / 72.0;
        let render_config = PdfRenderConfig::new().scale_page_by_factor(scale);
        let bitmap =
            page.render_with_config(&render_config)
                .map_err(|err| CoreError::PdfRenderFailed {
                    page: page_number_1based,
                    message: err.to_string(),
                })?;

        let dyn_img = bitmap
            .as_image()
            .map_err(|err| CoreError::PdfRenderFailed {
                page: page_number_1based,
                message: format!("Bitmap conversion failed: {err}"),
            })?;

        Ok(dyn_img.to_rgb8())
    }
}

/// Encodes an RGB page image into a base64 PNG thumbnail bounded by `max_width`.
pub fn encode_preview_png_base64(image: &RgbImage, max_width: u32) -> CoreResult<String> {
    let preview_cow;
    let target = if max_width > 0 && image.width() > max_width {
        let ratio = max_width as f32 / image.width() as f32;
        let target_height = ((image.height() as f32) * ratio).round().max(1.0) as u32;
        preview_cow =
            image::imageops::resize(image, max_width, target_height, FilterType::Triangle);
        &preview_cow
    } else {
        image
    };

    let mut png_bytes = Cursor::new(Vec::new());
    target
        .write_to(&mut png_bytes, ImageFormat::Png)
        .map_err(|err| CoreError::PdfRenderFailed {
            page: 0,
            message: format!("Failed to encode PNG preview: {err}"),
        })?;

    Ok(STANDARD.encode(png_bytes.into_inner()))
}
