pub mod chunker;
pub mod config;
pub mod env_file;
pub mod error;
pub mod glossary;
pub mod html_packer;
pub mod layout_ir;
pub mod llm_client;
pub mod models;
pub mod overlay;
pub mod page_layout;
pub mod pdf_engine;
pub mod pdf_export;
pub mod pipeline;
pub mod preview;
pub mod prompts;
pub mod review;
pub mod review_chat;
pub mod review_ops;
pub mod web_view;

pub use config::{AppConfig, LayoutMode, LlmProvider};
/// Where API keys are kept, next to the config file.
pub const ENV_FILE: &str = ".env";
pub use error::{Result, TranslateError};
pub use models::{
    ChunkEntry, ChunkManifest, ChunkPlan, FigureAsset, Manifest, PipelineEvent, PipelineStage,
    QaReport,
};
pub use pipeline::TranslationPipeline;
