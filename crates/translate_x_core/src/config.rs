use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::error::{Result, TranslateError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    Gemini,
    OpenRouter,
    OpenAiCompatible,
}

impl Default for LlmProvider {
    fn default() -> Self {
        Self::Gemini
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    /// BabelDOC-style deterministic layout IR: 0 LLM tokens for layout/HTML, 70-90% cheaper,
    /// and compatible with text-only LLMs (`deepseek-chat`, `deepseek-r1`, etc.).
    TokenSaver,
    /// Full Luka-Loop multimodal Vision mode: sends page PNGs to Vision LLM for scanned PDFs
    /// and complex visual layouts.
    VisionLukaLoop,
}

impl Default for LayoutMode {
    fn default() -> Self {
        Self::TokenSaver
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub provider: LlmProvider,
    #[serde(default)]
    pub layout_mode: LayoutMode,
    pub api_key: String,
    /// Used when `provider == OpenAiCompatible` (e.g. https://api.openai.com/v1 or http://localhost:11434/v1).
    pub base_url: String,
    /// Model name (e.g. "gemini-2.5-flash" / "gemini-2.5-pro" / "gpt-4o").
    pub model: String,
    /// Render DPI for page/figure extraction (36..=600).
    pub dpi: u32,
    /// Max pages per chunk for long documents (> 35 pages).
    pub max_chunk_pages: u32,
    /// JPEG quality used when optimizing photographic images for Base64 embedding.
    pub jpeg_quality: u8,
    /// Max embedded image width in pixels.
    pub max_image_width: u32,
    /// Optional Step 2.5: translate text directly inside Group B figures (default OFF).
    pub translate_figures: bool,
    /// Export an additional PDF file using Microsoft Edge headless after HTML passes Auto-QA.
    pub export_pdf: bool,
    /// Clean temp `work/` directory after `[QA PASS]`.
    pub clean_work_dir: bool,
    /// Max HTTP retry attempts for transient LLM API errors.
    pub max_retries: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            provider: LlmProvider::Gemini,
            layout_mode: LayoutMode::TokenSaver,
            api_key: String::new(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            model: "gemini-2.5-flash".to_string(),
            dpi: 180,
            max_chunk_pages: 20,
            jpeg_quality: 95,
            max_image_width: 1400,
            translate_figures: false,
            export_pdf: true,
            clean_work_dir: true,
            max_retries: 3,
        }
    }
}

impl AppConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let cfg: Self = serde_json::from_str(&raw)?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.api_key.trim().is_empty() && self.provider == LlmProvider::Gemini {
            return Err(TranslateError::Config(
                "Thiếu API key cho Gemini. Hãy nhập API key trong cài đặt.".to_string(),
            ));
        }
        if self.api_key.trim().is_empty() && self.provider == LlmProvider::OpenRouter {
            return Err(TranslateError::Config(
                "Thiếu API key cho OpenRouter. Hãy nhập OpenRouter API key trong cài đặt."
                    .to_string(),
            ));
        }
        if self.model.trim().is_empty() {
            return Err(TranslateError::Config("Tên model không được để trống.".to_string()));
        }
        if !(36..=600).contains(&self.dpi) {
            return Err(TranslateError::Config(
                "DPI phải nằm trong khoảng 36..=600.".to_string(),
            ));
        }
        if !(5..=50).contains(&self.max_chunk_pages) {
            return Err(TranslateError::Config(
                "max_chunk_pages phải nằm trong khoảng 5..=50.".to_string(),
            ));
        }
        Ok(())
    }
}
