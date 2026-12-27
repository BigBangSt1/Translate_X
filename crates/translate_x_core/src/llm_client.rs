use std::path::Path;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::Client;
use serde_json::{json, Value};

use crate::config::{AppConfig, LlmProvider};
use crate::error::{Result, TranslateError};

#[derive(Debug, Clone)]
pub struct ImageInput {
    pub mime_type: String,
    pub base64_data: String,
}

impl ImageInput {
    pub fn from_file(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let mime_type = match path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png")
            .to_lowercase()
            .as_str()
        {
            "jpg" | "jpeg" => "image/jpeg".to_string(),
            _ => "image/png".to_string(),
        };
        Ok(Self {
            mime_type,
            base64_data: BASE64.encode(bytes),
        })
    }
}

#[derive(Clone)]
pub struct LlmClient {
    http: Client,
    cfg: AppConfig,
}

impl LlmClient {
    pub fn new(cfg: AppConfig) -> Result<Self> {
        let http = Client::builder()
            .timeout(Duration::from_secs(180))
            .build()?;
        Ok(Self { http, cfg })
    }

    /// Sends a multimodal prompt (system instructions + user prompt + optional page/figure PNGs)
    /// to either Gemini or an OpenAI-compatible endpoint with retry & exponential backoff.
    pub async fn generate(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        images: &[ImageInput],
    ) -> Result<String> {
        let mut last_err = None;
        for attempt in 0..=self.cfg.max_retries {
            let res = match self.cfg.provider {
                LlmProvider::Gemini => self.call_gemini(system_prompt, user_prompt, images).await,
                LlmProvider::OpenRouter | LlmProvider::OpenAiCompatible => {
                    self.call_openai(system_prompt, user_prompt, images).await
                }
            };
            match res {
                Ok(text) => return Ok(strip_outer_code_fence(&text)),
                Err(e) => {
                    last_err = Some(e);
                    if attempt < self.cfg.max_retries {
                        let wait_secs = 2u64.pow(attempt.min(4));
                        tokio::time::sleep(Duration::from_secs(wait_secs)).await;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| TranslateError::LlmApi("Unknown LLM failure".to_string())))
    }

    async fn call_gemini(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        images: &[ImageInput],
    ) -> Result<String> {
        let base = self.cfg.base_url.trim_end_matches('/');
        let url = format!(
            "{base}/models/{}:generateContent?key={}",
            self.cfg.model, self.cfg.api_key
        );

        let mut parts = vec![json!({ "text": user_prompt })];
        for img in images {
            parts.push(json!({
                "inline_data": {
                    "mime_type": img.mime_type,
                    "data": img.base64_data
                }
            }));
        }

        let body = json!({
            "system_instruction": {
                "parts": [{ "text": system_prompt }]
            },
            "contents": [{
                "role": "user",
                "parts": parts
            }],
            "generationConfig": {
                "temperature": 0.1
            }
        });

        // Gemini takes the key in the URL, and reqwest errors print the URL: never let it through.
        let resp = self.http.post(&url).json(&body).send().await.map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        let val: Value = resp.json().await.map_err(reqwest::Error::without_url)?;
        if !status.is_success() {
            return Err(TranslateError::LlmApi(format!(
                "Gemini HTTP {status}: {val}"
            )));
        }

        val.pointer("/candidates/0/content/parts/0/text")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .ok_or_else(|| TranslateError::LlmApi(format!("Unexpected Gemini response: {val}")))
    }

    async fn call_openai(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        images: &[ImageInput],
    ) -> Result<String> {
        let base = self.cfg.base_url.trim_end_matches('/');
        let url = format!("{base}/chat/completions");

        let mut user_content = vec![json!({ "type": "text", "text": user_prompt })];
        for img in images {
            user_content.push(json!({
                "type": "image_url",
                "image_url": {
                    "url": format!("data:{};base64,{}", img.mime_type, img.base64_data)
                }
            }));
        }

        let body = json!({
            "model": self.cfg.model,
            "temperature": 0.1,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_content }
            ]
        });

        let mut req = self.http.post(&url).json(&body);
        if !self.cfg.api_key.trim().is_empty() {
            req = req.bearer_auth(&self.cfg.api_key);
        }
        if self.cfg.provider == LlmProvider::OpenRouter {
            req = req
                .header("HTTP-Referer", "https://github.com/Translate_X")
                .header("X-Title", "Translate_X");
        }

        let resp = req.send().await.map_err(reqwest::Error::without_url)?;
        let status = resp.status();
        let val: Value = resp.json().await.map_err(reqwest::Error::without_url)?;
        if !status.is_success() {
            return Err(TranslateError::LlmApi(format!(
                "OpenAI-compatible HTTP {status}: {val}"
            )));
        }

        val.pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .ok_or_else(|| TranslateError::LlmApi(format!("Unexpected OpenAI response: {val}")))
    }
}

/// Strips accidental outer ```markdown ... ``` or ```html ... ``` fences returned by an LLM.
pub fn strip_outer_code_fence(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map(|i| &rest[i + 1..])
            .unwrap_or(rest);
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim().to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connection_errors_do_not_leak_the_api_key() {
        let cfg = AppConfig {
            base_url: "http://127.0.0.1:9".to_string(),
            api_key: "SECRET-KEY".to_string(),
            max_retries: 0,
            ..Default::default()
        };
        let err = LlmClient::new(cfg).unwrap().generate("s", "u", &[]).await.unwrap_err();
        assert!(!format!("{err} {err:?}").contains("SECRET-KEY"));
    }

    #[test]
    fn strip_fence_works() {
        let raw = "```html\n<section id=\"pdf-page-1\"></section>\n```";
        assert_eq!(
            strip_outer_code_fence(raw),
            "<section id=\"pdf-page-1\"></section>"
        );
    }
}
