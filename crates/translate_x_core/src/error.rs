use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, TranslateError>;

#[derive(Debug, Error)]
pub enum TranslateError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Image error: {0}")]
    Image(#[from] image::ImageError),

    #[error("Regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("PDF file not found: {0}")]
    PdfNotFound(PathBuf),

    #[error("Safety limit exceeded: {0}")]
    SafetyLimit(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("PDF engine error: {0}")]
    PdfEngine(String),

    #[error("LLM API error: {0}")]
    LlmApi(String),

    #[error("Chunk validation error: {0}")]
    ChunkValidation(String),

    #[error("HTML Auto-QA failed with {0} issue(s):\n{1}")]
    QaFailed(usize, String),

    #[error("PDF export error: {0}")]
    PdfExport(String),
}
