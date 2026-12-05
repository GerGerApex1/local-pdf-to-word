//! PaddleOCR ONNX model management, caching, streaming downloads, and SHA-256 verification.

use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use directories::ProjectDirs;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::error::{CoreError, CoreResult};

const MODELSCOPE_REPO: &str = "greatv/oar-ocr";
const MODELSCOPE_REV: &str = "master";

/// Supported OCR recognition languages/scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OcrLanguage {
    /// English recognition (PP-OCRv5 English mobile model).
    #[default]
    English,
    /// Chinese + English + Japanese multilingual recognition (PP-OCRv5 mobile model).
    ChineseEnglish,
    /// Latin script languages (PP-OCRv5 Latin mobile model).
    Latin,
    /// Japanese + CJK + English recognition (PP-OCRv5 multilingual mobile model).
    Japanese,
    /// Korean + English recognition (PP-OCRv5 Korean mobile model).
    Korean,
}

impl OcrLanguage {
    /// Directory slug used inside the model cache root.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::ChineseEnglish => "ch",
            Self::Latin => "latin",
            Self::Japanese => "ja",
            Self::Korean => "ko",
        }
    }

    /// Human-readable display label.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::English => "English (PP-OCRv5)",
            Self::ChineseEnglish => "Chinese & English (PP-OCRv5)",
            Self::Latin => "Latin Scripts (PP-OCRv5)",
            Self::Japanese => "Japanese & English (PP-OCRv5)",
            Self::Korean => "Korean & English (PP-OCRv5)",
        }
    }

    /// Model artifacts required for this language.
    #[must_use]
    pub fn specs(self) -> Vec<ModelFileSpec> {
        let det = ModelFileSpec::registered(
            ModelRole::Detection,
            "pp-ocrv5_mobile_det.onnx",
            Some("1eb7b4f7ab657ebd1c66d5f79bca7497f29768a2e3c15e52daecbba1a8e4a039"),
            Some(4_826_518),
        );
        let cls = ModelFileSpec::registered(
            ModelRole::Classification,
            "pp-lcnet_x0_25_textline_ori.onnx",
            Some("fb402220f39b183d64a68cd48d4bd53267a21354b6fc39370c2a83fbdad85b10"),
            Some(1_018_629),
        );

        let (rec, dict) = match self {
            Self::English => (
                ModelFileSpec::registered(
                    ModelRole::Recognition,
                    "en_pp-ocrv5_mobile_rec.onnx",
                    Some("8307465d3c9ef2ba4055c3bd0be55aafe11f518630212b7598b70ccb376028ac"),
                    Some(7_876_014),
                ),
                ModelFileSpec::registered(
                    ModelRole::Dictionary,
                    "ppocrv5_en_dict.txt",
                    Some("e025a66d31f327ba0c232e03f407ae8d105e1e709e7ccb3f408aa778c24e70d6"),
                    Some(1_416),
                ),
            ),
            Self::ChineseEnglish | Self::Japanese => (
                ModelFileSpec::registered(
                    ModelRole::Recognition,
                    "pp-ocrv5_mobile_rec.onnx",
                    Some("243a0f06d826761323e9045e9b113ab2c191c3aa50565585e628300b8eda0224"),
                    Some(16_562_373),
                ),
                ModelFileSpec::registered(
                    ModelRole::Dictionary,
                    "ppocrv5_dict.txt",
                    Some("d1979e9f794c464c0d2e0b70a7fe14dd978e9dc644c0e71f14158cdf8342af1b"),
                    Some(74_012),
                ),
            ),
            Self::Latin => (
                ModelFileSpec::registered(
                    ModelRole::Recognition,
                    "latin_pp-ocrv5_mobile_rec.onnx",
                    Some("e3a6bfeea1c8a01d6fccfd480a0bd363fd907f8c65931e228bb2736f5c3e142f"),
                    Some(8_069_614),
                ),
                ModelFileSpec::registered(
                    ModelRole::Dictionary,
                    "ppocrv5_latin_dict.txt",
                    Some("ccbcc45730b3fbbd9050c5bc74db6a99067141ef1035e3d14889a84a6b9b1aff"),
                    Some(2_616),
                ),
            ),
            Self::Korean => (
                ModelFileSpec::registered(
                    ModelRole::Recognition,
                    "korean_pp-ocrv5_mobile_rec.onnx",
                    Some("2d7ed96308065a86103325d22af07a88c4d06afc009f21602a4882342c0cc054"),
                    Some(13_446_374),
                ),
                ModelFileSpec::registered(
                    ModelRole::Dictionary,
                    "ppocrv5_korean_dict.txt",
                    Some("a88071c68c01707489baa79ebe0405b7beb5cca229f4fc94cc3ef992328802d7"),
                    Some(47_451),
                ),
            ),
        };

        vec![det, cls, rec, dict]
    }
}

impl fmt::Display for OcrLanguage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Functional role of an OCR artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRole {
    /// Text detection model (`det`).
    Detection,
    /// Text line orientation classifier (`cls`).
    Classification,
    /// Text recognition model (`rec`).
    Recognition,
    /// Character dictionary (`dict.txt`).
    Dictionary,
}

/// Descriptor for a single downloadable model or dictionary file.
#[derive(Debug, Clone)]
pub struct ModelFileSpec {
    /// Role in the OCR pipeline.
    pub role: ModelRole,
    /// Local filename inside the language cache folder.
    pub filename: &'static str,
    /// Remote download URL.
    pub url: String,
    /// Expected lowercase hex SHA-256 digest.
    pub sha256: Option<&'static str>,
    /// Expected file byte size when known.
    pub expected_bytes: Option<u64>,
}

impl ModelFileSpec {
    fn registered(
        role: ModelRole,
        filename: &'static str,
        sha256: Option<&'static str>,
        expected_bytes: Option<u64>,
    ) -> Self {
        let url = format!(
            "https://www.modelscope.cn/api/v1/models/{MODELSCOPE_REPO}/repo?Revision={MODELSCOPE_REV}&FilePath={filename}"
        );
        Self {
            role,
            filename,
            url,
            sha256,
            expected_bytes,
        }
    }
}

/// Resolved filesystem paths for a language's OCR model bundle.
#[derive(Debug, Clone)]
pub struct ModelPaths {
    /// Text detection ONNX path.
    pub det: PathBuf,
    /// Optional text line orientation ONNX path.
    pub cls: Option<PathBuf>,
    /// Text recognition ONNX path.
    pub rec: PathBuf,
    /// Character dictionary text file path.
    pub dict: PathBuf,
}

/// Cache inspection status for a language's OCR models.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCacheStatus {
    /// Language queried.
    pub language: OcrLanguage,
    /// Directory where models for this language are stored.
    pub models_dir: PathBuf,
    /// Whether all required model files are present locally.
    pub ready: bool,
    /// Missing model filenames, if any.
    pub missing_files: Vec<String>,
}

/// Streaming download progress update for a single model file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgress {
    /// Filename currently being downloaded or verified.
    pub file_name: String,
    /// 1-based index of the current file.
    pub file_index: usize,
    /// Total number of files in the download batch.
    pub total_files: usize,
    /// Bytes downloaded so far for the current file.
    pub bytes_downloaded: u64,
    /// Total expected bytes when provided by server headers or manifest.
    pub total_bytes: Option<u64>,
}

/// Manages local caching, downloading, and SHA-256 verification for PaddleOCR models.
#[derive(Debug, Clone)]
pub struct ModelManager {
    root_dir: PathBuf,
}

impl ModelManager {
    /// Creates a `ModelManager` rooted in the OS local app-data directory.
    pub fn new() -> CoreResult<Self> {
        let dirs = ProjectDirs::from("com", "local-pdf-to-word", "pdf2word").ok_or_else(|| {
            CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Could not determine OS app-data directory",
            ))
        })?;
        Ok(Self {
            root_dir: dirs.data_local_dir().join("models"),
        })
    }

    /// Creates a `ModelManager` using an explicit cache root directory.
    #[must_use]
    pub fn with_root_dir(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    /// Returns the cache directory for `language`.
    #[must_use]
    pub fn language_dir(&self, language: OcrLanguage) -> PathBuf {
        self.root_dir.join(language.slug())
    }

    /// Inspects whether all model files for `language` exist locally.
    #[must_use]
    pub fn status(&self, language: OcrLanguage) -> ModelCacheStatus {
        let dir = self.language_dir(language);
        let mut missing_files = Vec::new();
        for spec in language.specs() {
            let path = dir.join(spec.filename);
            let ok = path
                .metadata()
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false);
            if !ok {
                missing_files.push(spec.filename.to_string());
            }
        }
        ModelCacheStatus {
            language,
            models_dir: dir,
            ready: missing_files.is_empty(),
            missing_files,
        }
    }

    /// Resolves cached model paths for `language`, returning `ModelNotFound` if any file is absent.
    pub fn resolve_cached_paths(&self, language: OcrLanguage) -> CoreResult<ModelPaths> {
        let status = self.status(language);
        if !status.ready {
            return Err(CoreError::ModelNotFound {
                language: language.display_name().to_string(),
                missing_files: status.missing_files,
            });
        }
        let dir = self.language_dir(language);
        let mut det = None;
        let mut cls = None;
        let mut rec = None;
        let mut dict = None;

        for spec in language.specs() {
            let path = dir.join(spec.filename);
            match spec.role {
                ModelRole::Detection => det = Some(path),
                ModelRole::Classification => cls = Some(path),
                ModelRole::Recognition => rec = Some(path),
                ModelRole::Dictionary => dict = Some(path),
            }
        }

        let det = det.ok_or_else(|| CoreError::ModelNotFound {
            language: language.display_name().to_string(),
            missing_files: vec!["detection model".to_string()],
        })?;
        let rec = rec.ok_or_else(|| CoreError::ModelNotFound {
            language: language.display_name().to_string(),
            missing_files: vec!["recognition model".to_string()],
        })?;
        let dict = dict.ok_or_else(|| CoreError::ModelNotFound {
            language: language.display_name().to_string(),
            missing_files: vec!["character dictionary".to_string()],
        })?;

        Ok(ModelPaths {
            det,
            cls,
            rec,
            dict,
        })
    }

    /// Verifies that the file at `path` matches `expected_hex` (case-insensitive SHA-256).
    pub fn verify_sha256(path: &Path, expected_hex: &str) -> CoreResult<()> {
        let file = File::open(path)?;
        let mut reader = BufReader::new(file);
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];

        loop {
            let read_len = reader.read(&mut buffer)?;
            if read_len == 0 {
                break;
            }
            hasher.update(&buffer[..read_len]);
        }

        let actual = hex::encode(hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected_hex) {
            return Err(CoreError::ChecksumMismatch {
                file: path.display().to_string(),
                expected: expected_hex.to_ascii_lowercase(),
                actual,
            });
        }

        Ok(())
    }

    /// Ensures all models for `language` are cached and SHA-256 verified, downloading missing or corrupted files.
    pub async fn ensure_models<F>(
        &self,
        language: OcrLanguage,
        cancel: &CancellationToken,
        mut on_progress: F,
    ) -> CoreResult<ModelPaths>
    where
        F: FnMut(DownloadProgress) + Send,
    {
        let dir = self.language_dir(language);
        tokio::fs::create_dir_all(&dir).await?;

        let specs = language.specs();
        let total_files = specs.len();

        let client = reqwest::Client::builder()
            .user_agent(concat!("local-pdf-to-word/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|err| CoreError::ModelDownloadFailed {
                url: MODELSCOPE_REPO.to_string(),
                message: err.to_string(),
            })?;

        for (index, spec) in specs.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(CoreError::Cancelled);
            }

            let target = dir.join(spec.filename);
            let file_index = index + 1;

            if is_valid_cached_file(&target, spec) {
                let len = target.metadata().map(|m| m.len()).unwrap_or(0);
                on_progress(DownloadProgress {
                    file_name: spec.filename.to_string(),
                    file_index,
                    total_files,
                    bytes_downloaded: len,
                    total_bytes: spec.expected_bytes.or(Some(len)),
                });
                continue;
            }

            download_single_file(
                &client,
                spec,
                &target,
                file_index,
                total_files,
                cancel,
                &mut on_progress,
            )
            .await?;
        }

        self.resolve_cached_paths(language)
    }
}

fn is_valid_cached_file(path: &Path, spec: &ModelFileSpec) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    if let Some(expected_bytes) = spec.expected_bytes {
        if meta.len() != expected_bytes {
            return false;
        }
    }
    if let Some(expected_sha) = spec.sha256 {
        ModelManager::verify_sha256(path, expected_sha).is_ok()
    } else {
        true
    }
}

async fn download_single_file<F>(
    client: &reqwest::Client,
    spec: &ModelFileSpec,
    target: &Path,
    file_index: usize,
    total_files: usize,
    cancel: &CancellationToken,
    on_progress: &mut F,
) -> CoreResult<()>
where
    F: FnMut(DownloadProgress) + Send,
{
    let response =
        client
            .get(&spec.url)
            .send()
            .await
            .map_err(|err| CoreError::ModelDownloadFailed {
                url: spec.url.clone(),
                message: err.to_string(),
            })?;

    if !response.status().is_success() {
        return Err(CoreError::ModelDownloadFailed {
            url: spec.url.clone(),
            message: format!("HTTP status {}", response.status()),
        });
    }

    let total_bytes = response.content_length().or(spec.expected_bytes);
    let part_path = target.with_file_name(format!(".{}.part", spec.filename));

    if part_path.exists() {
        let _ = tokio::fs::remove_file(&part_path).await;
    }

    let mut file = tokio::fs::File::create(&part_path).await?;
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut bytes_downloaded: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        if cancel.is_cancelled() {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(CoreError::Cancelled);
        }

        let chunk = chunk_res.map_err(|err| CoreError::ModelDownloadFailed {
            url: spec.url.clone(),
            message: err.to_string(),
        })?;

        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        bytes_downloaded = bytes_downloaded.saturating_add(chunk.len() as u64);

        on_progress(DownloadProgress {
            file_name: spec.filename.to_string(),
            file_index,
            total_files,
            bytes_downloaded,
            total_bytes,
        });
    }

    file.flush().await?;
    drop(file);

    if let Some(expected_sha) = spec.sha256 {
        let actual_sha = hex::encode(hasher.finalize());
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(CoreError::ChecksumMismatch {
                file: spec.filename.to_string(),
                expected: expected_sha.to_ascii_lowercase(),
                actual: actual_sha,
            });
        }
    }

    if target.exists() {
        let _ = tokio::fs::remove_file(target).await;
    }
    tokio::fs::rename(&part_path, target).await?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ModelManager, OcrLanguage};
    use crate::error::CoreError;
    use sha2::{Digest, Sha256};

    #[test]
    fn verifies_matching_and_rejects_mismatched_sha256() {
        let temp_dir =
            std::env::temp_dir().join(format!("pdf2word-sha-test-{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).ok();
        let file_path = temp_dir.join("sample.bin");
        let payload = b"paddleocr-onnx-sample-weights";
        assert!(std::fs::write(&file_path, payload).is_ok());

        let expected = hex::encode(Sha256::digest(payload));
        assert!(ModelManager::verify_sha256(&file_path, &expected).is_ok());
        assert!(ModelManager::verify_sha256(&file_path, &expected.to_uppercase()).is_ok());

        let mismatch = ModelManager::verify_sha256(
            &file_path,
            "0000000000000000000000000000000000000000000000000000000000000000",
        );
        assert!(matches!(mismatch, Err(CoreError::ChecksumMismatch { .. })));

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn reports_missing_models_in_empty_cache_dir() {
        let temp_dir =
            std::env::temp_dir().join(format!("pdf2word-cache-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let mgr = ModelManager::with_root_dir(temp_dir.clone());
        let status = mgr.status(OcrLanguage::English);
        assert!(!status.ready);
        assert_eq!(status.missing_files.len(), 4);
        assert!(matches!(
            mgr.resolve_cached_paths(OcrLanguage::English),
            Err(CoreError::ModelNotFound { .. })
        ));
    }
}
