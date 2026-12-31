use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::env_file;
use crate::error::{Result, TranslateError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LlmProvider {
    Gemini,
    OpenRouter,
    OpenAiCompatible,
}

impl LlmProvider {
    /// The `.env` / environment variable that holds this provider's key.
    pub fn key_variable(self) -> &'static str {
        match self {
            Self::Gemini => "GEMINI_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
            // Not OPENAI_API_KEY: a real OpenAI key must not reach whatever server is set here.
            Self::OpenAiCompatible => "OPENAI_COMPATIBLE_API_KEY",
        }
    }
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
    /// Kept in `.env`, never written to the config file. Config files of older versions still
    /// have it, so it is read.
    #[serde(default, skip_serializing)]
    pub api_key: String,
    /// Used when `provider == OpenAiCompatible` (e.g. https://api.openai.com/v1 or http://localhost:11434/v1).
    pub base_url: String,
    /// TokenSaver mode: send the picture of a scanned page along with its recognised text, so
    /// that the LLM can put wrong symbols right. Costs more tokens; text-only models need it off.
    #[serde(default = "enabled")]
    pub check_scans_with_image: bool,
    /// Where exports and translation sessions are written, as chosen in the settings.
    #[serde(default = "default_output_dir")]
    pub output_dir: PathBuf,
    /// Folders chosen before: translations already made stay in them.
    #[serde(default)]
    pub earlier_output_dirs: Vec<PathBuf>,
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

fn default_output_dir() -> PathBuf {
    PathBuf::from("output")
}

fn enabled() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            provider: LlmProvider::Gemini,
            layout_mode: LayoutMode::TokenSaver,
            api_key: String::new(),
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            check_scans_with_image: true,
            output_dir: default_output_dir(),
            earlier_output_dirs: Vec::new(),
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

    /// Takes the current provider's key from `.env` or the environment, if either has one.
    pub fn load_api_key(&mut self, env_path: &Path) -> Result<()> {
        if let Some(key) = env_file::lookup(env_path, self.provider.key_variable())? {
            self.api_key = key;
        }
        Ok(())
    }

    /// Writes the current provider's key to `.env` if it changed. Returns whether it wrote.
    pub fn save_api_key(&self, env_path: &Path) -> Result<bool> {
        let name = self.provider.key_variable();
        let key = self.api_key.trim();
        if env_file::lookup(env_path, name)?.unwrap_or_default() == key {
            return Ok(false);
        }
        env_file::set(env_path, name, key)?;
        Ok(true)
    }

    /// Changes provider, saving the key typed for the old one and loading the new one's.
    pub fn switch_provider(&mut self, provider: LlmProvider, env_path: &Path) -> Result<()> {
        if provider != self.provider {
            self.save_api_key(env_path)?;
            self.provider = provider;
            self.api_key.clear();
            self.load_api_key(env_path)?;
        }
        Ok(())
    }

    /// Changes the folder, keeping the old one to look for translations in.
    pub fn set_output_dir(&mut self, dir: PathBuf) {
        if dir == self.output_dir {
            return;
        }
        let old = std::mem::replace(&mut self.output_dir, dir);
        self.earlier_output_dirs.retain(|d| *d != old && *d != self.output_dir);
        self.earlier_output_dirs.push(old);
    }

    pub fn validate(&self) -> Result<()> {
        if self.api_key.trim().is_empty() && self.provider == LlmProvider::Gemini {
            return Err(TranslateError::Config(
                "Thiếu API key cho Gemini. Hãy nhập trong cài đặt hoặc đặt GEMINI_API_KEY trong .env.".to_string(),
            ));
        }
        if self.api_key.trim().is_empty() && self.provider == LlmProvider::OpenRouter {
            return Err(TranslateError::Config(
                "Thiếu API key cho OpenRouter. Hãy nhập trong cài đặt hoặc đặt OPENROUTER_API_KEY trong .env."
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::tests::temp_dir;

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = temp_dir(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_config_file_never_holds_the_api_key() {
        let path = folder("config_1").join("config.json");
        let cfg = AppConfig { api_key: "SECRET".to_string(), ..Default::default() };
        cfg.save(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("SECRET"));
        assert_eq!(AppConfig::load(&path).unwrap().api_key, "");
    }

    #[test]
    fn a_key_in_an_old_config_file_is_still_read() {
        let path = folder("config_2").join("config.json");
        let mut json = serde_json::to_value(AppConfig::default()).unwrap();
        json["api_key"] = "OLD".into();
        std::fs::write(&path, json.to_string()).unwrap();
        assert_eq!(AppConfig::load(&path).unwrap().api_key, "OLD");
    }

    #[test]
    fn each_provider_has_its_own_key_in_env() {
        let env = folder("config_3").join(".env");
        std::fs::write(&env, "GEMINI_API_KEY=g\nOPENROUTER_API_KEY=r\n").unwrap();
        let mut cfg = AppConfig::default();
        cfg.load_api_key(&env).unwrap();
        assert_eq!(cfg.api_key, "g");

        cfg.api_key = "g2".to_string();
        cfg.switch_provider(LlmProvider::OpenRouter, &env).unwrap();
        assert_eq!((cfg.provider, cfg.api_key.as_str()), (LlmProvider::OpenRouter, "r"));
        cfg.switch_provider(LlmProvider::OpenAiCompatible, &env).unwrap();
        assert_eq!(cfg.api_key, "");
        cfg.switch_provider(LlmProvider::Gemini, &env).unwrap();
        assert_eq!(cfg.api_key, "g2");
    }

    #[test]
    fn the_chosen_folder_is_remembered() {
        let path = folder("config_folder").join("config.json");
        let mut cfg = AppConfig::default();
        cfg.set_output_dir("D:/dich".into());
        cfg.save(&path).unwrap();
        let loaded = AppConfig::load(&path).unwrap();
        assert_eq!(loaded.output_dir, PathBuf::from("D:/dich"));
        assert_eq!(loaded.earlier_output_dirs, [PathBuf::from("output")]);
    }

    #[test]
    fn a_config_without_a_folder_means_output() {
        let path = folder("config_no_folder").join("config.json");
        let mut json = serde_json::to_value(AppConfig::default()).unwrap();
        let fields = json.as_object_mut().unwrap();
        fields.remove("output_dir");
        fields.remove("earlier_output_dirs");
        std::fs::write(&path, json.to_string()).unwrap();
        assert_eq!(AppConfig::load(&path).unwrap().output_dir, PathBuf::from("output"));
    }

    #[test]
    fn folders_chosen_before_are_listed_once_and_without_the_current_one() {
        let mut cfg = AppConfig::default();
        for dir in ["a", "a", "b", "a"] {
            cfg.set_output_dir(dir.into());
        }
        assert_eq!(cfg.output_dir, PathBuf::from("a"));
        assert_eq!(cfg.earlier_output_dirs, [PathBuf::from("output"), PathBuf::from("b")]);
    }

    #[test]
    fn saving_writes_only_a_changed_key() {
        let env = folder("config_4").join(".env");
        let mut cfg = AppConfig::default();
        assert!(!cfg.save_api_key(&env).unwrap());
        assert!(!env.exists());
        cfg.api_key = " typed ".to_string();
        assert!(cfg.save_api_key(&env).unwrap());
        assert!(!cfg.save_api_key(&env).unwrap());
        assert_eq!(std::fs::read_to_string(&env).unwrap(), "GEMINI_API_KEY=typed\n");
    }
}
