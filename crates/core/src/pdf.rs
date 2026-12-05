//! Streaming PDF rasterizer, graceful PDFium discovery, and automatic download from `bblanchon/pdfium-binaries`.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use directories::ProjectDirs;
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use image::imageops::FilterType;
use image::{ImageFormat, RgbImage};
use pdfium_render::prelude::*;
use serde::Serialize;
use tar::Archive;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, CoreResult};

/// Environment variable allowing users or packagers to specify a custom PDFium library path.
pub const PDFIUM_LIB_PATH_ENV: &str = "PDFIUM_LIB_PATH";

/// Base URL for downloading the latest precompiled PDFium archives from `bblanchon/pdfium-binaries`.
pub const PDFIUM_RELEASES_BASE_URL: &str =
    "https://github.com/bblanchon/pdfium-binaries/releases/latest/download";

/// Minimum byte increment between progress callbacks while streaming the PDFium archive.
const PROGRESS_EMIT_STEP_BYTES: u64 = 64 * 1024;

/// Process-wide initialized PDFium instance paired with its resolved library path (if loaded by path).
static PDFIUM_INSTANCE: OnceLock<(Pdfium, Option<PathBuf>)> = OnceLock::new();
static PDFIUM_INIT_LOCK: Mutex<()> = Mutex::new(());

/// Descriptor for a platform-specific `bblanchon/pdfium-binaries` release archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfiumAssetSpec {
    /// Archive filename on GitHub releases (e.g. `pdfium-win-x64.tgz`).
    pub asset_name: &'static str,
    /// Direct download URL for the archive.
    pub url: String,
    /// Shared library filename expected inside the archive (e.g. `pdfium.dll`).
    pub library_filename: &'static str,
}

/// Current stage of an automatic PDFium download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfiumDownloadStage {
    /// Streaming the `.tgz` release archive over HTTPS.
    Downloading,
    /// Extracting the platform shared library from the downloaded `.tgz`.
    Extracting,
}

/// Progress update emitted while downloading and extracting PDFium.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfiumDownloadProgress {
    /// Release archive filename being fetched.
    pub asset_name: String,
    /// Platform shared library filename being installed.
    pub library_filename: String,
    /// Current download/extraction stage.
    pub stage: PdfiumDownloadStage,
    /// Bytes downloaded so far.
    pub bytes_downloaded: u64,
    /// Total expected archive size when known.
    pub total_bytes: Option<u64>,
}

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

/// Returns the managed local app-data directory where automatically downloaded PDFium binaries are stored.
pub fn managed_pdfium_dir() -> CoreResult<PathBuf> {
    let dirs = ProjectDirs::from("com", "local-pdf-to-word", "pdf2word").ok_or_else(|| {
        CoreError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Could not determine OS app-data directory",
        ))
    })?;
    Ok(dirs.data_local_dir().join("pdfium"))
}

const fn current_target_env() -> &'static str {
    #[cfg(target_env = "musl")]
    {
        "musl"
    }
    #[cfg(not(target_env = "musl"))]
    {
        ""
    }
}

/// Resolves the `bblanchon/pdfium-binaries` release archive metadata for the given target tuple.
pub fn pdfium_asset_for_target(os: &str, arch: &str, env: &str) -> CoreResult<PdfiumAssetSpec> {
    let (asset_name, library_filename) = match (os, arch, env) {
        ("windows", "x86_64", _) => ("pdfium-win-x64.tgz", "pdfium.dll"),
        ("windows", "aarch64", _) => ("pdfium-win-arm64.tgz", "pdfium.dll"),
        ("windows", "x86", _) => ("pdfium-win-x86.tgz", "pdfium.dll"),
        ("macos", "aarch64", _) => ("pdfium-mac-arm64.tgz", "libpdfium.dylib"),
        ("macos", "x86_64", _) => ("pdfium-mac-x64.tgz", "libpdfium.dylib"),
        ("linux", "x86_64", "musl") => ("pdfium-linux-musl-x64.tgz", "libpdfium.so"),
        ("linux", "aarch64", "musl") => ("pdfium-linux-musl-arm64.tgz", "libpdfium.so"),
        ("linux", "x86", "musl") => ("pdfium-linux-musl-x86.tgz", "libpdfium.so"),
        ("linux", "arm", "musl") => ("pdfium-linux-musl-arm.tgz", "libpdfium.so"),
        ("linux", "x86_64", _) => ("pdfium-linux-x64.tgz", "libpdfium.so"),
        ("linux", "aarch64", _) => ("pdfium-linux-arm64.tgz", "libpdfium.so"),
        ("linux", "x86", _) => ("pdfium-linux-x86.tgz", "libpdfium.so"),
        ("linux", "arm", _) => ("pdfium-linux-arm.tgz", "libpdfium.so"),
        _ => {
            return Err(CoreError::PdfiumDownloadFailed {
                url: PDFIUM_RELEASES_BASE_URL.to_string(),
                message: format!(
                    "Unsupported OS/architecture for automatic PDFium download: {os}/{arch}"
                ),
            });
        }
    };

    Ok(PdfiumAssetSpec {
        asset_name,
        url: format!("{PDFIUM_RELEASES_BASE_URL}/{asset_name}"),
        library_filename,
    })
}

/// Resolves the `bblanchon/pdfium-binaries` release archive metadata for the current host platform.
pub fn current_platform_pdfium_asset() -> CoreResult<PdfiumAssetSpec> {
    pdfium_asset_for_target(
        std::env::consts::OS,
        std::env::consts::ARCH,
        current_target_env(),
    )
}

/// Extracts `expected_filename` from a `.tgz` archive into `dest_dir`, writing atomically via a temporary file.
fn extract_pdfium_from_tgz(
    archive_path: &Path,
    expected_filename: &str,
    dest_dir: &Path,
    url: &str,
) -> CoreResult<PathBuf> {
    let file = File::open(archive_path)?;
    let gz = GzDecoder::new(BufReader::new(file));
    let mut archive = Archive::new(gz);
    let expected_os = OsStr::new(expected_filename);

    let entries = archive
        .entries()
        .map_err(|err| CoreError::PdfiumDownloadFailed {
            url: url.to_string(),
            message: format!("Failed to read PDFium archive entries: {err}"),
        })?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|err| CoreError::PdfiumDownloadFailed {
            url: url.to_string(),
            message: format!("Corrupted PDFium archive entry: {err}"),
        })?;

        if !entry.header().entry_type().is_file() {
            continue;
        }

        let entry_path = entry
            .path()
            .map_err(|err| CoreError::PdfiumDownloadFailed {
                url: url.to_string(),
                message: format!("Invalid path inside PDFium archive: {err}"),
            })?;

        if entry_path.file_name() != Some(expected_os) {
            continue;
        }

        let part_path = dest_dir.join(format!(".{expected_filename}.part"));
        if part_path.exists() {
            let _ = std::fs::remove_file(&part_path);
        }

        let write_result = (|| -> std::io::Result<()> {
            let mut out = File::create(&part_path)?;
            std::io::copy(&mut entry, &mut out)?;
            use std::io::Write as _;
            out.flush()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&part_path);
            return Err(CoreError::Io(err));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let perms = std::fs::Permissions::from_mode(0o755);
            if let Err(err) = std::fs::set_permissions(&part_path, perms) {
                let _ = std::fs::remove_file(&part_path);
                return Err(CoreError::Io(err));
            }
        }

        let final_path = dest_dir.join(expected_filename);
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        if let Err(err) = std::fs::rename(&part_path, &final_path) {
            let _ = std::fs::remove_file(&part_path);
            return Err(CoreError::Io(err));
        }

        return Ok(final_path);
    }

    Err(CoreError::PdfiumDownloadFailed {
        url: url.to_string(),
        message: format!(
            "Downloaded archive did not contain expected shared library '{expected_filename}'"
        ),
    })
}

/// Downloads and extracts the platform PDFium shared library from `bblanchon/pdfium-binaries` into `dest_dir`.
pub async fn download_pdfium_to_dir<F>(
    dest_dir: &Path,
    cancel: &CancellationToken,
    mut on_progress: F,
) -> CoreResult<PathBuf>
where
    F: FnMut(PdfiumDownloadProgress) + Send,
{
    if cancel.is_cancelled() {
        return Err(CoreError::Cancelled);
    }

    let spec = current_platform_pdfium_asset()?;
    tokio::fs::create_dir_all(dest_dir).await?;

    let client = reqwest::Client::builder()
        .user_agent(concat!("local-pdf-to-word/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|err| CoreError::PdfiumDownloadFailed {
            url: spec.url.clone(),
            message: err.to_string(),
        })?;

    let response =
        client
            .get(&spec.url)
            .send()
            .await
            .map_err(|err| CoreError::PdfiumDownloadFailed {
                url: spec.url.clone(),
                message: err.to_string(),
            })?;

    if !response.status().is_success() {
        return Err(CoreError::PdfiumDownloadFailed {
            url: spec.url.clone(),
            message: format!("HTTP status {}", response.status()),
        });
    }

    let total_bytes = response.content_length();
    let archive_part = dest_dir.join(format!(".{}.part", spec.asset_name));
    if archive_part.exists() {
        let _ = tokio::fs::remove_file(&archive_part).await;
    }

    let mut archive_file = tokio::fs::File::create(&archive_part).await?;
    let mut stream = response.bytes_stream();
    let mut bytes_downloaded: u64 = 0;
    let mut last_reported_bytes: u64 = 0;

    on_progress(PdfiumDownloadProgress {
        asset_name: spec.asset_name.to_string(),
        library_filename: spec.library_filename.to_string(),
        stage: PdfiumDownloadStage::Downloading,
        bytes_downloaded: 0,
        total_bytes,
    });

    while let Some(chunk_res) = stream.next().await {
        if cancel.is_cancelled() {
            drop(archive_file);
            let _ = tokio::fs::remove_file(&archive_part).await;
            return Err(CoreError::Cancelled);
        }

        let chunk = match chunk_res {
            Ok(chunk) => chunk,
            Err(err) => {
                drop(archive_file);
                let _ = tokio::fs::remove_file(&archive_part).await;
                return Err(CoreError::PdfiumDownloadFailed {
                    url: spec.url.clone(),
                    message: err.to_string(),
                });
            }
        };

        if let Err(err) = archive_file.write_all(&chunk).await {
            drop(archive_file);
            let _ = tokio::fs::remove_file(&archive_part).await;
            return Err(CoreError::Io(err));
        }

        bytes_downloaded = bytes_downloaded.saturating_add(chunk.len() as u64);
        if bytes_downloaded.saturating_sub(last_reported_bytes) >= PROGRESS_EMIT_STEP_BYTES {
            last_reported_bytes = bytes_downloaded;
            on_progress(PdfiumDownloadProgress {
                asset_name: spec.asset_name.to_string(),
                library_filename: spec.library_filename.to_string(),
                stage: PdfiumDownloadStage::Downloading,
                bytes_downloaded,
                total_bytes,
            });
        }
    }

    archive_file.flush().await?;
    drop(archive_file);

    if cancel.is_cancelled() {
        let _ = tokio::fs::remove_file(&archive_part).await;
        return Err(CoreError::Cancelled);
    }

    on_progress(PdfiumDownloadProgress {
        asset_name: spec.asset_name.to_string(),
        library_filename: spec.library_filename.to_string(),
        stage: PdfiumDownloadStage::Extracting,
        bytes_downloaded,
        total_bytes: total_bytes.or(Some(bytes_downloaded)),
    });

    let archive_for_extract = archive_part.clone();
    let dest_for_extract = dest_dir.to_path_buf();
    let expected_lib = spec.library_filename;
    let url_for_err = spec.url.clone();

    let extract_res = tokio::task::spawn_blocking(move || {
        extract_pdfium_from_tgz(
            &archive_for_extract,
            expected_lib,
            &dest_for_extract,
            &url_for_err,
        )
    })
    .await;

    let _ = tokio::fs::remove_file(&archive_part).await;

    match extract_res {
        Ok(res) => res,
        Err(join_err) => Err(CoreError::PdfiumDownloadFailed {
            url: spec.url,
            message: format!("PDFium extraction task failed: {join_err}"),
        }),
    }
}

/// Ensures PDFium is available locally, automatically downloading from `bblanchon/pdfium-binaries` if missing.
pub async fn ensure_pdfium_library<F>(
    custom_path: Option<&Path>,
    cancel: &CancellationToken,
    on_progress: F,
) -> CoreResult<PdfiumStatus>
where
    F: FnMut(PdfiumDownloadProgress) + Send,
{
    let existing = discover_pdfium_library(custom_path);
    if existing.available {
        return Ok(existing);
    }

    let dest_dir = managed_pdfium_dir()?;
    download_pdfium_to_dir(&dest_dir, cancel, on_progress).await?;

    let status = discover_pdfium_library(custom_path);
    if status.available {
        Ok(status)
    } else {
        Err(CoreError::PdfiumDownloadFailed {
            url: current_platform_pdfium_asset()
                .map(|s| s.url)
                .unwrap_or_else(|_| PDFIUM_RELEASES_BASE_URL.to_string()),
            message: format!(
                "PDFium was extracted to {} but could not be discovered",
                dest_dir.display()
            ),
        })
    }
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

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::fs::File;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use pdfium_render::prelude::Pdfium;
    use tar::{Builder, Header};

    use super::{
        current_platform_pdfium_asset, extract_pdfium_from_tgz, pdfium_asset_for_target,
        PDFIUM_RELEASES_BASE_URL,
    };
    use crate::error::CoreError;

    #[test]
    fn maps_supported_platforms_to_bblanchon_assets() {
        let win = pdfium_asset_for_target("windows", "x86_64", "msvc").expect("win x64");
        assert_eq!(win.asset_name, "pdfium-win-x64.tgz");
        assert_eq!(win.library_filename, "pdfium.dll");
        assert_eq!(
            win.url,
            format!("{PDFIUM_RELEASES_BASE_URL}/pdfium-win-x64.tgz")
        );

        let mac = pdfium_asset_for_target("macos", "aarch64", "").expect("mac arm64");
        assert_eq!(mac.asset_name, "pdfium-mac-arm64.tgz");
        assert_eq!(mac.library_filename, "libpdfium.dylib");

        let linux_gnu = pdfium_asset_for_target("linux", "x86_64", "gnu").expect("linux gnu");
        assert_eq!(linux_gnu.asset_name, "pdfium-linux-x64.tgz");
        assert_eq!(linux_gnu.library_filename, "libpdfium.so");

        let linux_musl = pdfium_asset_for_target("linux", "aarch64", "musl").expect("linux musl");
        assert_eq!(linux_musl.asset_name, "pdfium-linux-musl-arm64.tgz");
        assert_eq!(linux_musl.library_filename, "libpdfium.so");

        let unsupported = pdfium_asset_for_target("freebsd", "riscv64", "");
        assert!(matches!(
            unsupported,
            Err(CoreError::PdfiumDownloadFailed { .. })
        ));
    }

    #[test]
    fn current_platform_asset_matches_pdfium_render_library_name() {
        let spec = current_platform_pdfium_asset().expect("supported host platform");
        assert_eq!(
            OsStr::new(spec.library_filename),
            Pdfium::pdfium_platform_library_name().as_os_str()
        );
    }

    #[test]
    fn extracts_expected_shared_library_from_tgz_and_ignores_other_files() {
        let temp_dir = std::env::temp_dir().join(format!(
            "pdf2word-pdfium-extract-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");

        let archive_path = temp_dir.join("pdfium-win-x64.tgz");
        let payload = b"fake-pdfium-binary-payload";

        {
            let file = File::create(&archive_path).expect("create tgz");
            let gz = GzEncoder::new(file, Compression::default());
            let mut tar = Builder::new(gz);

            let mut lib_hdr = Header::new_gnu();
            let import_lib = b"import-lib";
            lib_hdr.set_size(import_lib.len() as u64);
            lib_hdr.set_mode(0o644);
            lib_hdr.set_cksum();
            tar.append_data(&mut lib_hdr, "lib/pdfium.dll.lib", &import_lib[..])
                .expect("append import lib");

            let mut dll_hdr = Header::new_gnu();
            dll_hdr.set_size(payload.len() as u64);
            dll_hdr.set_mode(0o755);
            dll_hdr.set_cksum();
            tar.append_data(&mut dll_hdr, "bin/pdfium.dll", &payload[..])
                .expect("append dll");

            tar.finish().expect("finish tar");
        }

        let extracted = extract_pdfium_from_tgz(
            &archive_path,
            "pdfium.dll",
            &temp_dir,
            "https://example.test/pdfium-win-x64.tgz",
        )
        .expect("extract pdfium.dll");

        assert_eq!(extracted, temp_dir.join("pdfium.dll"));
        assert_eq!(std::fs::read(&extracted).expect("read extracted"), payload);

        let missing = extract_pdfium_from_tgz(
            &archive_path,
            "libpdfium.so",
            &temp_dir,
            "https://example.test/pdfium-win-x64.tgz",
        );
        assert!(matches!(
            missing,
            Err(CoreError::PdfiumDownloadFailed { .. })
        ));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
