//! Typed error definitions for the PDF-to-Word core pipeline.

use thiserror::Error;

/// Convenience result alias for core pipeline operations.
pub type CoreResult<T> = Result<T, CoreError>;

/// Structured errors returned by `pdf2word-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    /// PDFium dynamic library could not be located on the host system.
    #[error(
        "PDFium shared library was not found. Searched locations: {}",
        if .searched.is_empty() {
            "<none>".to_string()
        } else {
            .searched.join(", ")
        }
    )]
    PdfiumNotFound {
        /// Paths checked while probing for PDFium.
        searched: Vec<String>,
    },

    /// Downloading or extracting the precompiled PDFium library failed.
    #[error("Failed to download PDFium from {url}: {message}")]
    PdfiumDownloadFailed {
        /// Source URL.
        url: String,
        /// Underlying failure message.
        message: String,
    },

    /// Opening a PDF file via PDFium failed.
    #[error("Failed to load PDF document: {0}")]
    PdfLoadFailed(String),

    /// Rasterizing a specific PDF page failed.
    #[error("Failed to render PDF page {page}: {message}")]
    PdfRenderFailed {
        /// 1-based page number.
        page: usize,
        /// Underlying failure message.
        message: String,
    },

    /// User-supplied page range string is invalid or out of bounds.
    #[error("Invalid page range: {0}")]
    InvalidPageRange(String),

    /// Required PaddleOCR model or dictionary files are not cached locally.
    #[error(
        "Missing OCR model files for {language}: {}",
        .missing_files.join(", ")
    )]
    ModelNotFound {
        /// Language identifier.
        language: String,
        /// Missing file names.
        missing_files: Vec<String>,
    },

    /// Downloading an OCR model file failed.
    #[error("Failed to download model from {url}: {message}")]
    ModelDownloadFailed {
        /// Source URL.
        url: String,
        /// Underlying failure message.
        message: String,
    },

    /// Downloaded or cached file failed SHA-256 verification.
    #[error("SHA-256 checksum mismatch for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// File name or path.
        file: String,
        /// Expected lowercase hex digest.
        expected: String,
        /// Actual lowercase hex digest.
        actual: String,
    },

    /// Initializing the OCR engine failed.
    #[error("Failed to initialize PaddleOCR engine: {0}")]
    OcrInitFailed(String),

    /// Running OCR inference on a page failed.
    #[error("OCR inference failed on page {page}: {message}")]
    OcrInferenceFailed {
        /// 1-based page number.
        page: usize,
        /// Underlying failure message.
        message: String,
    },

    /// Generating or writing the output `.docx` file failed.
    #[error("Failed to write DOCX document: {0}")]
    DocxWriteFailed(String),

    /// Operation was cancelled via cancellation token.
    #[error("Operation cancelled by user")]
    Cancelled,

    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
